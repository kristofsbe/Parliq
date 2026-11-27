//! The Polly egg's Squawk Report (13 §7): a few playful totals over History, computed
//! locally by one read-only SQL query. Nothing here writes, and nothing leaves the machine.

use crate::StoreError;
use crate::read::StoreReader;

/// What the Squawk Report shows. Counts are over every take still in History; numbers
/// that History can't support yet are `None` and shown as `—`, never invented.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SquawkReport {
    pub takes: u64,
    /// Words in the final text (the latest version: kept, else cleaned).
    pub words: u64,
    /// The vocabulary term the dictionary stage put back most often, and how often.
    pub most_mangled: Option<(String, u64)>,
    /// Held-back edits the negation guard (G2) stopped: the "not"s it protected.
    pub nots_protected: u64,
    /// Every held-back edit ("kept as said").
    pub kept_as_said: u64,
    /// Key-up → transcript of the original versions (the stored timing; History doesn't
    /// record when the target app showed the text), fastest and median, in ms.
    pub fastest_ms: Option<u64>,
    pub median_ms: Option<u64>,
}

const SQL: &str = "
WITH latest AS (
    SELECT v.clean_record_json AS rec,
           CASE WHEN t.text_purged_at_ms IS NULL
                THEN trim(COALESCE(v.kept_text, v.clean_text, '')) ELSE '' END AS txt,
           (SELECT json_extract(o.timing_json, '$.key_up_to_transcript_ns')
              FROM transcript_versions o
             WHERE o.take_id = t.id AND o.purpose = 'original') AS kut
      FROM takes t
      LEFT JOIN transcript_versions v ON v.take_id = t.id AND v.ordinal =
           (SELECT MAX(ordinal) FROM transcript_versions WHERE take_id = t.id)
),
term AS (
    SELECT json_extract(p.value, '$.replacement') AS name, count(*) AS n
      FROM latest, json_each(latest.rec, '$.record.applied') AS p
     WHERE json_extract(p.value, '$.stage') = 'S5Dictionary'
     GROUP BY name ORDER BY n DESC, name LIMIT 1
),
held AS (
    SELECT count(*) AS n,
           COALESCE(SUM(json_extract(h.value, '$.by.Guard') = 'G2Negations'), 0) AS nots
      FROM latest, json_each(latest.rec, '$.record.held_back') AS h
),
lat AS (SELECT kut FROM latest WHERE kut IS NOT NULL ORDER BY kut)
SELECT (SELECT count(*) FROM latest),
       (SELECT COALESCE(SUM(CASE WHEN txt = '' THEN 0
                    ELSE length(txt) - length(replace(txt, ' ', '')) + 1 END), 0) FROM latest),
       (SELECT name FROM term), (SELECT n FROM term),
       (SELECT nots FROM held), (SELECT n FROM held),
       (SELECT MIN(kut) FROM lat),
       (SELECT kut FROM lat LIMIT 1 OFFSET (SELECT (count(*) - 1) / 2 FROM lat))";

impl StoreReader {
    /// The Squawk Report, in one query over Studio's read-only connection.
    pub fn squawk(&self) -> Result<SquawkReport, StoreError> {
        let ms = |ns: Option<i64>| ns.map(|n| (n.max(0) as u64) / 1_000_000);
        Ok(self.conn().query_row(SQL, [], |r| {
            let name: Option<String> = r.get(2)?;
            let n: Option<i64> = r.get(3)?;
            Ok(SquawkReport {
                takes: r.get::<_, i64>(0)?.max(0) as u64,
                words: r.get::<_, i64>(1)?.max(0) as u64,
                most_mangled: name.zip(n.map(|n| n.max(0) as u64)),
                nots_protected: r.get::<_, i64>(4)?.max(0) as u64,
                kept_as_said: r.get::<_, i64>(5)?.max(0) as u64,
                fastest_ms: ms(r.get(6)?),
                median_ms: ms(r.get(7)?),
            })
        })?)
    }
}
