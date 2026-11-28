//! Studio › Vocabulary (13 §3.3.3) and the teach sheet (§2.12): state and handlers.
//!
//! The library comes from the agent (02b `ListVocabulary`, with `GetSettings`' rule
//! revision) on a worker thread, so the UI thread never waits. Without an agent it is
//! read from the store read-only, and saves and previews say they need the agent (Studio
//! never writes the store). Every change is one 02b `EditVocabulary`, compare-and-set on
//! the rule revision; the agent publishes it for the next take and invalidates
//! `Topic::Vocabulary`, which re-reads the list. A teach preview is 02b `TeachPreview`.
//! The gate verdicts, the candidate compile check and the test field run `parliq-clean`
//! here (13 §3.3.3: the test field runs in-process), through [`parliq_clean::teach`].

use crate::app::{Studio, Tab};
use crate::ipc_client::{CALL_TIMEOUT, Client, refused};
use parliq_clean::teach;
use parliq_clean::{CleanConfig, CleanInput, CommonWords, Rules, Scratch, Style, Target};
use parliq_core::TakeId;
use parliq_core::text::{
    NewTerm, RulesWarning, TermId, TermSpec, UserRuleSpec, VocabularyEdit, VocabularyEntry,
};
use parliq_ipc::{IpcRequest, IpcResponse, Page, TeachChange};
use rune::{Key, KeyEvent, TextEdit, Tx};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 13 §3.3.3: previews wait for typing to pause.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// The editable library as the agent (or the store) reported it.
#[derive(Clone, Debug, Default)]
pub struct Library {
    pub terms: Vec<TermSpec>,
    pub rules: Vec<UserRuleSpec>,
    /// The rule revision new takes use: every save compare-and-sets on it.
    pub rules_revision: u64,
    /// USED (13 §3.3.3): takes each term changed, from History; empty when unknown.
    pub used: std::collections::HashMap<TermId, u64>,
}

impl Library {
    fn from_entries(entries: Vec<VocabularyEntry>, rules_revision: u64) -> Self {
        let mut l = Library {
            rules_revision,
            ..Library::default()
        };
        for e in entries {
            match e {
                VocabularyEntry::Term { term, .. } => l.terms.push(term),
                VocabularyEntry::Rule { rule, .. } => l.rules.push(rule),
            }
        }
        l
    }
}

/// A teach preview from the agent.
#[derive(Clone, Debug)]
pub struct Preview {
    pub matches: u64,
    pub scanned: u64,
    pub changes: Vec<TeachChange>,
    pub focus: Option<TeachChange>,
}

pub enum PreviewState {
    Idle,
    Waiting,
    Ready(Preview),
    Failed(String),
}

enum Job {
    List,
    Save {
        expected: u64,
        edit: VocabularyEdit,
        what: String,
        teach: bool,
    },
    Preview {
        seq: u64,
        expected: u64,
        edit: VocabularyEdit,
        focus: Option<TakeId>,
    },
    Import {
        expected: u64,
        edits: Vec<VocabularyEdit>,
        what: String,
    },
}

enum Done {
    Listed(Result<Library, String>),
    Imported {
        what: String,
        result: Result<u64, String>,
    },
    Saved {
        what: String,
        teach: bool,
        result: Result<u64, String>,
    },
    Preview {
        seq: u64,
        result: Result<Preview, String>,
    },
}

/// What the gates and the compiler say about the form or the teach sheet, recomputed
/// only when its fields change.
#[derive(Clone, Debug, Default)]
pub struct Check {
    /// The edit to save; `None` when there's nothing valid to save.
    pub edit: Option<VocabularyEdit>,
    /// Compile errors: shown inline, they block the save (13 §3.3.3).
    pub errors: Vec<String>,
    /// Gate verdicts and compile warnings, one line each.
    pub lines: Vec<String>,
}

/// The term form (new or edit). Its text fields live in [`VocabState`].
pub struct TermForm {
    pub id: Option<TermId>,
    pub keep_case: bool,
}

/// The teach sheet (13 §3.3.3), opened from a History take.
pub struct TeachSheet {
    pub take: TakeId,
    pub keep_case: bool,
    /// `[preview]` expands the list of affected takes.
    pub expanded: bool,
    pub preview: PreviewState,
    /// The edit and revision the shown (or awaited) preview is for.
    sent: Option<(VocabularyEdit, u64)>,
    seq: u64,
    changed_at: Instant,
}

/// The test field's last result (13 §3.3.3).
pub struct TestOut {
    pub text: String,
    pub patches: Vec<String>,
    pub held: Vec<String>,
    pub micros: u64,
}

/// `[import csv]` (13 §3.3.3): the pasted text and its preview.
pub struct ImportSheet {
    pub text: TextEdit,
    seen: String,
    /// Rule revision `plan` was built against; any library update invalidates the plan
    /// so a stale preview can never overwrite a newer vocabulary edit.
    seen_revision: Option<u64>,
    pub plan: crate::vocab_import::Plan,
}

pub struct VocabState {
    pub import: Option<ImportSheet>,
    /// Imports that landed this session (dev harness).
    pub imports: u32,
    jobs: Option<Sender<Job>>,
    client: Option<Arc<Client>>,
    local: Option<parliq_store::StoreReader>,
    done: Arc<Mutex<VecDeque<Done>>>,
    waker: Option<rune::Waker>,
    pub library: Option<Library>,
    pub list_error: Option<String>,
    /// The current library compiled here, for the test field.
    compiled: Option<Rules>,
    common: Option<CommonWords>,
    pub search: TextEdit,
    pub selected: Option<TermId>,
    pub form: Option<TermForm>,
    pub form_canonical: TextEdit,
    pub form_typed: TextEdit,
    pub form_sounds: TextEdit,
    pub form_check: Check,
    form_seen: String,
    pub confirm_delete: Option<TermId>,
    pub notice: Option<String>,
    /// Saves that landed this session (dev harness waits on it).
    pub saves: u32,
    pub teach: Option<TeachSheet>,
    pub teach_heard: TextEdit,
    pub teach_canonical: TextEdit,
    pub teach_typed: TextEdit,
    pub teach_check: Check,
    teach_seen: String,
    /// The text selected in History's detail: what `T` prefills as heard.
    pub heard: String,
    pub test: TextEdit,
    test_seen: String,
    pub test_out: Option<TestOut>,
    seq: u64,
}

impl Default for VocabState {
    fn default() -> Self {
        Self {
            import: None,
            imports: 0,
            jobs: None,
            client: None,
            local: None,
            done: Arc::default(),
            waker: None,
            library: None,
            list_error: None,
            compiled: None,
            common: None,
            search: TextEdit::new(""),
            selected: None,
            form: None,
            form_canonical: TextEdit::new(""),
            form_typed: TextEdit::new(""),
            form_sounds: TextEdit::new(""),
            form_check: Check::default(),
            form_seen: String::new(),
            confirm_delete: None,
            notice: None,
            saves: 0,
            teach: None,
            teach_heard: TextEdit::new(""),
            teach_canonical: TextEdit::new(""),
            teach_typed: TextEdit::new(""),
            teach_check: Check::default(),
            teach_seen: String::new(),
            heard: String::new(),
            test: TextEdit::new(""),
            test_seen: String::new(),
            test_out: None,
            seq: 0,
        }
    }
}

impl VocabState {
    /// Starts the request worker on the agent connection, or opens the store read-only
    /// when there's no agent (`data_dir`), and loads the library.
    pub fn connect(&mut self, client: Option<Arc<Client>>, data_dir: Option<&Path>) {
        match client {
            Some(c) => {
                let (tx, rx) = mpsc::channel::<Job>();
                let (cl, done) = (c.clone(), self.done.clone());
                let spawned = std::thread::Builder::new()
                    .name("studio-vocab".into())
                    .spawn(move || {
                        for job in rx {
                            let d = perform(&cl, job);
                            if let Ok(mut q) = done.lock() {
                                q.push_back(d);
                            }
                            cl.wake();
                        }
                    });
                match spawned {
                    Ok(_) => {
                        self.jobs = Some(tx);
                        self.client = Some(c);
                    }
                    Err(e) => self.list_error = Some(format!("vocabulary worker: {e}")),
                }
            }
            None => {
                self.local = data_dir.and_then(|d| {
                    parliq_store::StoreReader::open_read_only(d)
                        .map_err(|e| tracing::warn!(error = %e, "vocabulary unavailable"))
                        .ok()
                });
            }
        }
        self.reload();
    }

    pub fn set_waker(&mut self, w: rune::Waker) {
        self.waker = Some(w);
    }

    pub fn connected(&self) -> bool {
        self.jobs.is_some() && self.client.as_ref().is_some_and(|c| c.alive())
    }

    fn send(&mut self, job: Job) {
        let job = match &self.jobs {
            Some(tx) if self.client.as_ref().is_some_and(|c| c.alive()) => match tx.send(job) {
                Ok(()) => return,
                Err(mpsc::SendError(job)) => job,
            },
            _ => job,
        };
        // No agent: read the store, refuse the rest (13 §1: Studio never writes it).
        let d = match job {
            Job::List => Done::Listed(match &self.local {
                Some(r) => r
                    .vocabulary()
                    .map(|(e, rev, _)| {
                        let mut l = Library::from_entries(e, rev);
                        l.used = r.term_usage().unwrap_or_default();
                        l
                    })
                    .map_err(|e| e.to_string()),
                None => Err("no vocabulary: open Studio from Parliq's menu".into()),
            }),
            Job::Save { what, teach, .. } => Done::Saved {
                what,
                teach,
                result: Err(NEEDS_AGENT.into()),
            },
            Job::Import { what, .. } => Done::Imported {
                what,
                result: Err(NEEDS_AGENT.into()),
            },
            Job::Preview { seq, .. } => Done::Preview {
                seq,
                result: Err(NEEDS_AGENT.into()),
            },
        };
        if let Ok(mut q) = self.done.lock() {
            q.push_back(d);
        }
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub fn reload(&mut self) {
        self.send(Job::List);
    }

    fn common(&mut self) -> &CommonWords {
        self.common.get_or_insert_with(CommonWords::shipped)
    }

    /// Terms matching the search box (name, typed form or a spelling, any case).
    pub fn visible_terms(&self) -> Vec<&TermSpec> {
        let Some(lib) = &self.library else {
            return Vec::new();
        };
        let q = self.search.text.trim().to_lowercase();
        lib.terms
            .iter()
            .filter(|t| {
                q.is_empty()
                    || t.canonical.to_lowercase().contains(&q)
                    || t.typed
                        .as_deref()
                        .is_some_and(|x| x.to_lowercase().contains(&q))
                    || t.sounds_like.iter().any(|s| s.to_lowercase().contains(&q))
            })
            .collect()
    }

    /// The gate's notes for a stored term (13 §3.3.3: an ash line under the row).
    pub fn term_notes(&self, t: &TermSpec) -> (bool, Vec<String>) {
        let Some(common) = &self.common else {
            return (false, Vec::new());
        };
        let c = teach::check_term(
            &t.canonical,
            t.typed.as_deref(),
            &t.sounds_like,
            t.force_risky,
            common,
        );
        (c.risky(), c.notes(&t.canonical))
    }

    // ------------------------------------------------------------ the term form

    /// `⌘N`: a new term.
    pub fn new_term(&mut self, tx: &mut Tx) {
        self.open_form(None);
        tx.focus("vocab-canonical", true);
    }

    /// `⏎`: edit the selected term.
    pub fn edit_selected(&mut self, tx: &mut Tx) {
        let Some(t) = self.selected_term().cloned() else {
            return;
        };
        self.open_form(Some(&t));
        tx.focus("vocab-sounds", true);
    }

    pub fn open_form(&mut self, t: Option<&TermSpec>) {
        self.confirm_delete = None;
        self.form_canonical = TextEdit::new(t.map_or("", |t| t.canonical.as_str()));
        self.form_typed = TextEdit::new(t.and_then(|t| t.typed.as_deref()).unwrap_or(""));
        self.form_sounds = TextEdit::new(t.map(|t| t.sounds_like.join(", ")).unwrap_or_default());
        self.form = Some(TermForm {
            id: t.map(|t| t.id),
            keep_case: t.is_some_and(|t| t.keep_case),
        });
        self.form_seen = String::from("\u{0}");
    }

    pub fn close_form(&mut self) {
        self.form = None;
        self.form_check = Check::default();
    }

    pub fn toggle_form_case(&mut self) {
        if let Some(f) = &mut self.form {
            f.keep_case = !f.keep_case;
            self.form_seen.clear();
        }
    }

    fn selected_term(&self) -> Option<&TermSpec> {
        let id = self.selected?;
        self.library.as_ref()?.terms.iter().find(|t| t.id == id)
    }

    /// Re-checks the form when a field changed: the edit it would save, the gate lines for
    /// each spelling, and the candidate library compiled here (errors block the save).
    fn check_form(&mut self) {
        let Some(form) = &self.form else { return };
        let key = format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            self.form_canonical.text, self.form_typed.text, self.form_sounds.text, form.keep_case
        );
        if key == self.form_seen {
            return;
        }
        self.form_seen = key;
        let (id, keep_case) = (form.id, form.keep_case);
        let canonical = self.form_canonical.text.trim().to_owned();
        let typed = Some(self.form_typed.text.trim().to_owned()).filter(|t| !t.is_empty());
        let sounds: Vec<String> = self
            .form_sounds
            .text
            .split([',', '·'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let force_risky = id
            .and_then(|i| self.library.as_ref()?.terms.iter().find(|t| t.id == i))
            .is_some_and(|t| t.force_risky);
        let mut check = Check::default();
        if canonical.is_empty() {
            check.errors.push("a term needs a name".into());
            self.form_check = check;
            return;
        }
        let gate = teach::check_term(
            &canonical,
            typed.as_deref(),
            &sounds,
            force_risky,
            self.common(),
        );
        check.lines = gate
            .spellings
            .iter()
            .map(|(s, g)| g.line(s))
            .chain(gate.common_name.then(|| {
                format!("\"{canonical}\" is a common word: its case is restored only when the model capitalised it")
            }))
            .collect();
        let edit = match id {
            Some(id) => VocabularyEdit::UpdateTerm(TermSpec {
                id,
                canonical,
                typed,
                sounds_like: sounds,
                keep_case,
                force_risky,
            }),
            None => VocabularyEdit::AddTerm(NewTerm {
                canonical,
                typed,
                sounds_like: sounds,
                keep_case,
                force_risky: false,
            }),
        };
        self.finish_check(&mut check, &edit);
        if check.errors.is_empty() {
            check.edit = Some(edit);
        }
        self.form_check = check;
    }

    /// Compiles the library with `edit` applied: errors block, warnings become lines.
    fn finish_check(&self, check: &mut Check, edit: &VocabularyEdit) {
        let Some(lib) = &self.library else {
            check.errors.push("the vocabulary hasn't loaded".into());
            return;
        };
        match teach::apply_edit(&lib.terms, &lib.rules, edit) {
            Err(e) => check.errors.push(e.to_string()),
            Ok((terms, rules)) => match Rules::compile(&terms, &rules) {
                // Only the edited term's warnings: the rest of the library isn't this edit.
                Ok((_, warnings)) => check.lines.extend(
                    warnings
                        .iter()
                        .filter(|w| match (w, edited_term(&lib.terms, edit)) {
                            (RulesWarning::RiskySpelling { .. }, _) => false,
                            (
                                RulesWarning::ContainsNegation { owner, .. }
                                | RulesWarning::ContainsNumber { owner, .. }
                                | RulesWarning::ChangesPronoun { owner, .. }
                                | RulesWarning::ChangesQuantifier { owner, .. },
                                Some(id),
                            ) => *owner == parliq_core::text::Owner::Term(id),
                            _ => false,
                        })
                        .map(teach::warning_line),
                ),
                Err(errors) => check.errors.extend(errors.iter().map(ToString::to_string)),
            },
        }
    }

    /// `⏎` in the form: saves it through the agent.
    pub fn save_form(&mut self) {
        self.check_form();
        let Some(edit) = self.form_check.edit.clone() else {
            self.notice = Some(
                self.form_check
                    .errors
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "nothing to save".into()),
            );
            return;
        };
        let what = match &edit {
            VocabularyEdit::AddTerm(t) => format!("added {}", t.canonical),
            VocabularyEdit::UpdateTerm(t) => format!("saved {}", t.canonical),
            _ => "saved".into(),
        };
        self.save(edit, what, false);
    }

    /// `[import csv]` (13 §3.3.3): opens the paste field; the preview follows its text.
    pub fn open_import(&mut self, tx: &mut Tx) {
        self.close_form();
        self.import = Some(ImportSheet {
            text: TextEdit::new(""),
            seen: String::from("\u{0}"),
            seen_revision: None,
            plan: crate::vocab_import::Plan::default(),
        });
        tx.focus("vocab-import-text", true);
    }

    /// The import sheet holding `text`, as if pasted (the dev harness).
    #[cfg(feature = "dev-harness")]
    pub fn import_text(&mut self, text: &str) {
        self.close_form();
        self.import = Some(ImportSheet {
            text: TextEdit::new(text),
            seen: String::from("\u{0}"),
            seen_revision: None,
            plan: crate::vocab_import::Plan::default(),
        });
    }

    pub fn close_import(&mut self) {
        self.import = None;
    }

    /// Re-plans the import when the pasted text or the loaded library revision changed.
    fn check_import(&mut self) {
        let current_rev = self.library.as_ref().map(|l| l.rules_revision);
        let Some(sheet) = &self.import else { return };
        if sheet.text.text == sheet.seen && sheet.seen_revision == current_rev {
            return;
        }
        let text = sheet.text.text.clone();
        let plan = match &self.library {
            Some(lib) => {
                let common = self.common.get_or_insert_with(CommonWords::shipped);
                crate::vocab_import::plan(&text, &lib.terms, &lib.rules, common)
            }
            None => crate::vocab_import::Plan {
                errors: vec!["the vocabulary hasn't loaded".into()],
                ..Default::default()
            },
        };
        if let Some(sheet) = &mut self.import {
            tracing::info!(summary = %plan.summary(), edits = plan.edits.len(), "import preview");
            sheet.seen = text;
            sheet.seen_revision = current_rev;
            sheet.plan = plan;
        }
    }

    /// `⏎ import N`: the previewed edits as one rule revision through the agent.
    pub fn save_import(&mut self) {
        self.check_import();
        let Some(sheet) = &self.import else { return };
        let plan = &sheet.plan;
        if let Some(e) = plan.errors.first() {
            self.notice = Some(format!("not imported · {e}"));
            return;
        }
        if plan.edits.is_empty() {
            self.notice = Some("nothing to import".into());
            return;
        }
        let Some(expected) = self.library.as_ref().map(|l| l.rules_revision) else {
            self.notice = Some("the vocabulary hasn't loaded".into());
            return;
        };
        use crate::vocab_import::RowKind;
        let what = format!(
            "imported {} new · {} updated",
            plan.count(|k| *k == RowKind::New),
            plan.count(|k| matches!(k, RowKind::Adds(_)))
        );
        let edits = plan.edits.clone();
        tracing::info!(edits = edits.len(), "vocabulary import confirmed");
        self.notice = Some(format!("{what}: sending to the agent"));
        self.send(Job::Import {
            expected,
            edits,
            what,
        });
    }

    /// `⌫`: asks once, deletes the selected term on the second press.
    pub fn delete_selected(&mut self) {
        let Some(t) = self.selected_term().cloned() else {
            return;
        };
        if self.confirm_delete != Some(t.id) {
            self.confirm_delete = Some(t.id);
            self.notice = Some(format!("press ⌫ again to delete {}", t.canonical));
            return;
        }
        self.confirm_delete = None;
        self.save(
            VocabularyEdit::DeleteTerm(t.id),
            format!("deleted {}", t.canonical),
            false,
        );
    }

    fn save(&mut self, edit: VocabularyEdit, what: String, teach: bool) {
        let Some(expected) = self.library.as_ref().map(|l| l.rules_revision) else {
            self.notice = Some("the vocabulary hasn't loaded".into());
            return;
        };
        tracing::info!(what = %what, "vocabulary save");
        self.notice = Some(format!("{what}: sending to the agent"));
        self.send(Job::Save {
            expected,
            edit,
            what,
            teach,
        });
    }

    pub fn step(&mut self, delta: isize) {
        let ids: Vec<TermId> = self.visible_terms().iter().map(|t| t.id).collect();
        if ids.is_empty() {
            return;
        }
        let at = self.selected.and_then(|s| ids.iter().position(|i| *i == s));
        let next = match at {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, ids.len() as isize - 1) as usize,
        };
        self.selected = Some(ids[next]);
        self.confirm_delete = None;
    }

    // ------------------------------------------------------------ the teach sheet

    pub fn close_teach(&mut self) {
        self.teach = None;
        self.teach_check = Check::default();
    }

    /// Re-checks the sheet when a field changed, and asks the agent for a preview once
    /// typing pauses.
    fn check_teach(&mut self, tx: &mut Tx) {
        let Some(sheet) = &self.teach else { return };
        let key = format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            self.teach_heard.text,
            self.teach_canonical.text,
            self.teach_typed.text,
            sheet.keep_case
        );
        if key != self.teach_seen {
            self.teach_seen = key;
            let heard = self.teach_heard.text.trim().to_owned();
            let canonical = self.teach_canonical.text.trim().to_owned();
            let typed = Some(self.teach_typed.text.trim().to_owned()).filter(|t| !t.is_empty());
            let keep_case = sheet.keep_case;
            let mut check = Check::default();
            if heard.is_empty() || canonical.is_empty() {
                check
                    .errors
                    .push("select what was heard and type what it should be".into());
            } else {
                let gate =
                    teach::check_heard(&heard, &canonical, typed.as_deref(), false, self.common());
                check.lines.push(gate.line(&heard));
                if gate.needs_confidence() {
                    check.lines.push(
                        "the daily model reports no word confidence, so it stays as heard".into(),
                    );
                }
                let lib = self.library.clone().unwrap_or_default();
                let edit =
                    teach::teach_edit(&lib.terms, &heard, &canonical, typed.as_deref(), keep_case);
                self.finish_check(&mut check, &edit);
                if check.errors.is_empty() {
                    check.edit = Some(edit);
                }
            }
            self.teach_check = check;
            if let Some(s) = &mut self.teach {
                s.changed_at = Instant::now();
            }
        }
        let (Some(edit), Some(rev)) = (
            self.teach_check.edit.clone(),
            self.library.as_ref().map(|l| l.rules_revision),
        ) else {
            return;
        };
        let Some(sheet) = &mut self.teach else { return };
        if sheet.sent.as_ref() == Some(&(edit.clone(), rev)) {
            return;
        }
        let wait = DEBOUNCE.saturating_sub(sheet.changed_at.elapsed());
        if !wait.is_zero() {
            tx.wake_after(wait);
            return;
        }
        self.seq += 1;
        sheet.seq = self.seq;
        sheet.sent = Some((edit.clone(), rev));
        sheet.preview = PreviewState::Waiting;
        let job = Job::Preview {
            seq: self.seq,
            expected: rev,
            edit,
            focus: Some(sheet.take),
        };
        self.send(job);
    }

    /// `⏎` in the sheet: saves the taught term (13 §3.3.3 `[teach ⏎]`).
    pub fn save_teach(&mut self) {
        let Some(edit) = self.teach_check.edit.clone() else {
            self.notice = Some(
                self.teach_check
                    .errors
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "nothing to teach".into()),
            );
            return;
        };
        let what = format!(
            "taught \"{}\" → {}",
            self.teach_heard.text.trim(),
            self.teach_canonical.text.trim()
        );
        self.save(edit, what, true);
    }

    // ------------------------------------------------------------ the test field

    fn run_test(&mut self) {
        if self.test.text == self.test_seen {
            return;
        }
        self.test_seen = self.test.text.clone();
        let text = self.test.text.trim();
        if text.is_empty() {
            self.test_out = None;
            return;
        }
        let Some(rules) = &self.compiled else {
            return;
        };
        let tr = parliq_core::Transcript {
            text: text.to_owned(),
            words: Vec::new(),
            language: None,
            audio_end: parliq_core::SampleIndex(0),
            fallback_reason: None,
            stats: Default::default(),
        };
        let input = CleanInput {
            transcript: &tr,
            style: Style::Light,
            target: Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: None,
        };
        let t0 = Instant::now();
        let mut scratch = Scratch::new();
        let r = parliq_clean::clean(&input, rules, &CleanConfig::default(), &mut scratch);
        let micros = t0.elapsed().as_micros() as u64;
        self.test_out = Some(TestOut {
            text: r.text.into_owned(),
            patches: r
                .applied
                .iter()
                .map(|p| format!("{} {}", stage(p.stage), p.rule.0))
                .collect(),
            held: r
                .held_back
                .iter()
                .map(|h| format!("◆ {} {}", h.detail, h.patch.rule.0))
                .collect(),
            micros,
        });
    }

    // ------------------------------------------------------------ replies

    fn apply(&mut self, d: Done) -> Option<String> {
        match d {
            Done::Listed(Ok(lib)) => {
                tracing::info!(
                    terms = lib.terms.len(),
                    rules = lib.rules.len(),
                    rules_revision = lib.rules_revision,
                    "vocabulary loaded"
                );
                self.compiled = Rules::compile(&lib.terms, &lib.rules).ok().map(|(r, _)| r);
                if self.common.is_none() {
                    self.common = Some(CommonWords::shipped());
                }
                if self
                    .selected
                    .is_some_and(|s| !lib.terms.iter().any(|t| t.id == s))
                {
                    self.selected = None;
                }
                self.library = Some(lib);
                self.list_error = None;
                // Checks, any open CSV import preview, and the test field follow the new library.
                self.form_seen.clear();
                self.teach_seen.clear();
                self.test_seen = String::from("\u{0}");
                if let Some(sheet) = &mut self.import {
                    sheet.seen_revision = None;
                }
                None
            }
            Done::Listed(Err(e)) => {
                self.list_error = Some(e);
                None
            }
            Done::Imported { what, result } => {
                tracing::info!(what = %what, ok = result.is_ok(), "vocabulary import saved");
                match result {
                    Ok(rev) => {
                        self.imports += 1;
                        self.saves += 1;
                        self.import = None;
                        self.notice = Some(format!(
                            "{what} · rule revision r{rev} · applies from the next take"
                        ));
                        self.reload();
                    }
                    Err(e) => {
                        if e.starts_with("Conflict") {
                            self.reload();
                        }
                        self.notice = Some(format!("{what} · {e}"));
                    }
                }
                None
            }
            Done::Saved {
                what,
                teach,
                result,
            } => {
                tracing::info!(what = %what, ok = result.is_ok(), "vocabulary saved");
                match result {
                    Ok(rev) => {
                        self.saves += 1;
                        let line =
                            format!("{what} · rule revision r{rev} · applies from the next take");
                        if teach {
                            self.close_teach();
                        } else {
                            self.close_form();
                        }
                        self.notice = Some(line.clone());
                        self.reload();
                        teach.then_some(line)
                    }
                    Err(e) => {
                        if e.starts_with("Conflict") {
                            self.reload();
                        }
                        let line = format!("{what} · {e}");
                        self.notice = Some(line.clone());
                        teach.then_some(line)
                    }
                }
            }
            Done::Preview { seq, result } => {
                let canonical = self.teach_canonical.text.trim().to_owned();
                let mut reload = false;
                if let Some(sheet) = &mut self.teach
                    && sheet.seq == seq
                {
                    sheet.preview = match result {
                        Ok(p) => {
                            tracing::info!(
                                matches = p.matches,
                                scanned = p.scanned,
                                focus_changes = p.focus.as_ref().map(|f| f.before != f.after),
                                focus_has_term = p
                                    .focus
                                    .as_ref()
                                    .is_some_and(|f| { f.after.contains(canonical.as_str()) }),
                                "teach preview shown"
                            );
                            PreviewState::Ready(p)
                        }
                        Err(e) => {
                            if e.starts_with("Conflict") {
                                sheet.sent = None;
                                reload = true;
                            }
                            PreviewState::Failed(e)
                        }
                    };
                }
                if reload {
                    self.reload();
                }
                None
            }
        }
    }
}

/// The term an edit adds or changes (a new term gets the next id, as `apply_edit` gives).
fn edited_term(terms: &[TermSpec], edit: &VocabularyEdit) -> Option<TermId> {
    match edit {
        VocabularyEdit::AddTerm(_) => {
            Some(TermId(terms.iter().map(|t| t.id.0).max().unwrap_or(0) + 1))
        }
        VocabularyEdit::UpdateTerm(t) => Some(t.id),
        _ => None,
    }
}

const NEEDS_AGENT: &str = "needs the agent: Parliq isn't running or its socket didn't answer";

fn stage(s: parliq_core::text::Stage) -> &'static str {
    use parliq_core::text::Stage::*;
    match s {
        S2Command => "S2",
        S3Filler => "S3",
        S4Repair => "S4",
        S5Dictionary => "S5",
        S5List => "S5L",
        S6Snap => "S6",
        S7Number => "S7",
        S8Style => "S8",
        S9Join => "S9",
    }
}

/// One job, blocking on the worker thread.
fn perform(c: &Client, job: Job) -> Done {
    let call = |r: IpcRequest| -> Result<IpcResponse, String> {
        let resp = c.call(r, CALL_TIMEOUT)?;
        match refused(&resp) {
            Some(m) => Err(m),
            None => Ok(resp),
        }
    };
    match job {
        Job::List => Done::Listed((|| {
            let mut entries = Vec::new();
            let mut cursor = None;
            loop {
                let IpcResponse::Vocabulary(page) = call(IpcRequest::ListVocabulary {
                    page: Page {
                        cursor: cursor.take(),
                        limit: parliq_ipc::MAX_PAGE,
                    },
                })?
                else {
                    return Err("unexpected reply".into());
                };
                entries.extend(page.items);
                match page.next_cursor {
                    Some(n) => cursor = Some(n),
                    None => break,
                }
            }
            let IpcResponse::Settings { rules_revision, .. } = call(IpcRequest::GetSettings)?
            else {
                return Err("unexpected reply".into());
            };
            let mut lib = Library::from_entries(entries, rules_revision);
            // USED is a nice-to-have: an older agent without it leaves the column blank.
            if let Ok(IpcResponse::TermUsage { counts }) = call(IpcRequest::TermUsage) {
                lib.used = counts.into_iter().map(|c| (c.term, c.takes)).collect();
            }
            Ok(lib)
        })()),
        Job::Save {
            expected,
            edit,
            what,
            teach,
        } => Done::Saved {
            what,
            teach,
            result: match call(IpcRequest::EditVocabulary {
                expected_rules: expected,
                edit,
            }) {
                Ok(IpcResponse::VocabularySaved { rules_revision, .. }) => Ok(rules_revision),
                Ok(_) => Err("unexpected reply".into()),
                Err(e) => Err(e),
            },
        },
        Job::Import {
            expected,
            edits,
            what,
        } => Done::Imported {
            what,
            result: match call(IpcRequest::ImportVocabulary {
                expected_rules: expected,
                edits,
            }) {
                Ok(IpcResponse::VocabularySaved { rules_revision, .. }) => Ok(rules_revision),
                Ok(_) => Err("unexpected reply".into()),
                Err(e) => Err(e),
            },
        },
        Job::Preview {
            seq,
            expected,
            edit,
            focus,
        } => Done::Preview {
            seq,
            result: match call(IpcRequest::TeachPreview {
                edit,
                expected_rules: expected,
                page: Page {
                    cursor: None,
                    limit: parliq_ipc::MAX_PAGE,
                },
                focus,
            }) {
                // The sheet shows the candidate's warnings from its own compile.
                Ok(IpcResponse::TeachPreview {
                    matches,
                    changes,
                    scanned,
                    focus,
                    ..
                }) => Ok(Preview {
                    matches,
                    scanned,
                    changes: changes.items,
                    focus: focus.map(|f| *f),
                }),
                Ok(_) => Err("unexpected reply".into()),
                Err(e) => Err(e),
            },
        },
    }
}

impl Studio {
    /// Before every frame: the worker's replies, form and sheet checks, the test field.
    pub fn poll_vocab(&mut self, tx: &mut Tx) -> bool {
        let done: Vec<Done> = self
            .vocab
            .done
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        let mut changed = !done.is_empty();
        for d in done {
            if let Some(line) = self.vocab.apply(d) {
                // A teach saved from History reports there too.
                self.notice = Some(line);
            }
        }
        let before = (
            self.vocab.form_seen.len(),
            self.vocab.teach_seen.len(),
            self.vocab.test_seen.len(),
        );
        self.vocab.check_form();
        self.vocab.check_import();
        self.vocab.check_teach(tx);
        self.vocab.run_test();
        changed |= before
            != (
                self.vocab.form_seen.len(),
                self.vocab.teach_seen.len(),
                self.vocab.test_seen.len(),
            );
        changed
    }

    /// `T` (13 §2.12): the teach sheet for the open take, prefilled with the text selected
    /// in its detail (heard) and the same text as the term to fix.
    pub fn open_teach(&mut self) {
        let Some(take) = self.detail().map(|d| d.summary.take) else {
            return;
        };
        let heard = self.vocab.heard.trim().to_owned();
        self.open_teach_with(take, &heard, &heard);
    }

    pub fn open_teach_with(&mut self, take: TakeId, heard: &str, canonical: &str) {
        let v = &mut self.vocab;
        v.teach_heard = TextEdit::new(heard);
        v.teach_canonical = TextEdit::new(canonical);
        v.teach_typed = TextEdit::new("");
        v.teach_seen = String::from("\u{0}");
        v.teach = Some(TeachSheet {
            take,
            keep_case: false,
            expanded: false,
            preview: PreviewState::Idle,
            sent: None,
            seq: 0,
            changed_at: Instant::now(),
        });
        if v.library.is_none() {
            v.reload();
        }
        tracing::info!(%take, heard = !heard.is_empty(), "teach sheet opened");
    }
}

/// Studio keys for the Vocabulary tab and the teach sheet (13 §4.4). `None` = not ours.
pub fn on_key(s: &mut Studio, e: &KeyEvent, tx: &mut Tx) -> Option<bool> {
    if s.vocab.teach.is_some() {
        return match &e.key {
            Key::Escape => {
                s.vocab.close_teach();
                Some(true)
            }
            Key::Enter => {
                s.vocab.save_teach();
                Some(true)
            }
            _ => None,
        };
    }
    let focused = tx.focused();
    let typing = focused.is_some_and(|f| f.starts_with("vocab-") || f == "search");
    if s.tab == Tab::History {
        return match &e.key {
            Key::Text(t) if !typing && !e.mods.cmd && t.eq_ignore_ascii_case("t") => {
                s.open_teach();
                Some(true)
            }
            _ => None,
        };
    }
    if s.tab != Tab::Vocabulary {
        return None;
    }
    let v = &mut s.vocab;
    if e.mods.cmd {
        return match &e.key {
            Key::Enter if v.import.is_some() => {
                v.save_import();
                Some(true)
            }
            Key::Command('n') => {
                v.new_term(tx);
                Some(true)
            }
            Key::Command('t') => {
                tx.focus("vocab-test", true);
                Some(true)
            }
            Key::Command('f') => {
                tx.focus("vocab-search", true);
                Some(true)
            }
            _ => None,
        };
    }
    let in_form =
        focused.is_some_and(|f| matches!(f, "vocab-canonical" | "vocab-typed" | "vocab-sounds"));
    Some(match &e.key {
        Key::Escape if v.import.is_some() => {
            v.close_import();
            tx.blur();
            true
        }
        // The paste field takes Return as a new line.
        Key::Enter if focused == Some("vocab-import-text") => return None,
        Key::Escape if v.form.is_some() => {
            v.close_form();
            tx.blur();
            true
        }
        Key::Enter if v.form.is_some() && (in_form || !typing) => {
            v.save_form();
            true
        }
        Key::Escape | Key::Enter if typing => {
            tx.blur();
            true
        }
        _ if typing => return None,
        Key::Up => {
            v.step(-1);
            true
        }
        Key::Down => {
            v.step(1);
            true
        }
        Key::Enter => {
            v.edit_selected(tx);
            true
        }
        Key::Backspace | Key::Delete => {
            v.delete_selected();
            true
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §1 (Studio never writes the store): without an agent, the library is
    // read from the store read-only, and a save or a teach preview answers "needs the
    // agent" instead of writing.
    #[test]
    fn without_agent_reads_and_refuses_writes() {
        let dir = std::env::temp_dir().join(format!(
            "parliq-studio-vocab-{}",
            parliq_core::RequestId::new()
        ));
        let (store, _) =
            parliq_store::Store::open(&dir, parliq_store::StoreOptions::default()).unwrap();
        drop(store);
        let mut v = VocabState::default();
        v.connect(None, Some(&dir));
        let done: Vec<Done> = v.done.lock().unwrap().drain(..).collect();
        for d in done {
            v.apply(d);
        }
        assert_eq!(v.library.as_ref().map(|l| l.rules_revision), Some(1));
        v.open_form(None);
        v.form_canonical = TextEdit::new("Ghostty");
        v.save_form();
        let done: Vec<Done> = v.done.lock().unwrap().drain(..).collect();
        assert!(matches!(
            &done[..],
            [Done::Saved { result: Err(m), .. }] if m.starts_with("needs the agent")
        ));
        let reader = parliq_store::StoreReader::open_read_only(&dir).unwrap();
        assert_eq!(reader.current_rules().unwrap().id, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // review 2026-11-28 C7: when the vocabulary library advances while a CSV import preview
    // is open, `check_import` / `save_import` must re-plan against the newer revision so a
    // stale UpdateTerm never overwrites a concurrent edit.
    #[test]
    fn stale_csv_preview_replans_when_library_advances() {
        let mut v = VocabState::default();
        let t_v1 = TermSpec {
            id: TermId(1),
            canonical: "Ghostty".into(),
            typed: None,
            sounds_like: vec!["ghosty".into()],
            keep_case: false,
            force_risky: false,
        };
        v.apply(Done::Listed(Ok(Library {
            terms: vec![t_v1],
            rules: vec![],
            rules_revision: 1,
            used: Default::default(),
        })));
        v.import = Some(ImportSheet {
            text: TextEdit::new("Ghostty,,goasty"),
            seen: String::from("\u{0}"),
            seen_revision: None,
            plan: crate::vocab_import::Plan::default(),
        });
        v.check_import();
        assert_eq!(v.import.as_ref().unwrap().seen_revision, Some(1));

        // Another edit lands at rules_revision 2, adding "ghost tea" to Ghostty.
        let t_v2 = TermSpec {
            id: TermId(1),
            canonical: "Ghostty".into(),
            typed: None,
            sounds_like: vec!["ghosty".into(), "ghost tea".into()],
            keep_case: false,
            force_risky: false,
        };
        v.apply(Done::Listed(Ok(Library {
            terms: vec![t_v2],
            rules: vec![],
            rules_revision: 2,
            used: Default::default(),
        })));
        v.check_import();
        let sheet = v.import.as_ref().unwrap();
        assert_eq!(sheet.seen_revision, Some(2));
        match sheet.plan.edits.as_slice() {
            [VocabularyEdit::UpdateTerm(u)] => {
                assert!(
                    u.sounds_like.contains(&"ghost tea".to_owned()),
                    "newer edit must be preserved: {:?}",
                    u.sounds_like
                );
                assert!(u.sounds_like.contains(&"goasty".to_owned()));
            }
            other => panic!("expected one UpdateTerm, got {other:?}"),
        }
    }
}
