//! The History search box (13 §3.3.2): words match raw and final text, and `is:` / `app:`
//! tokens filter by badge and target app.

use parliq_store::{HistoryBadge, HistoryFilter};

fn badge(name: &str) -> Option<HistoryBadge> {
    Some(match name {
        "held" => HistoryBadge::Held,
        "draft" => HistoryBadge::Draft,
        "sent" | "unconfirmed" => HistoryBadge::Unconfirmed,
        "pinned" => HistoryBadge::Pinned,
        "edited" => HistoryBadge::Edited,
        "cancelled" | "canceled" => HistoryBadge::Cancelled,
        "partial" | "cut" => HistoryBadge::Partial,
        _ => return None,
    })
}

/// Parses the search box. An unknown `is:` token is searched as text, so nothing the user
/// types is silently dropped.
pub fn parse(input: &str) -> HistoryFilter {
    let mut f = HistoryFilter::default();
    for token in input.split_whitespace() {
        let lower = token.to_lowercase();
        if let Some(b) = lower.strip_prefix("is:").and_then(badge) {
            if !f.badges.contains(&b) {
                f.badges.push(b);
            }
        } else if let Some(app) = lower.strip_prefix("app:").filter(|a| !a.is_empty()) {
            f.app = Some(app.to_owned());
        } else {
            f.text.push(token.to_owned());
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §3.3.2 search: `is:held is:draft is:sent is:pinned app:ghostty` filter,
    // other words search text, and an unknown `is:` token is kept as text.
    #[test]
    fn parses_badges_app_and_words() {
        type Case<'a> = (&'a str, &'a [&'a str], Option<&'a str>, &'a [HistoryBadge]);
        let cases: &[Case] = &[
            ("", &[], None, &[]),
            ("omarchy bench", &["omarchy", "bench"], None, &[]),
            (
                "is:held app:Ghostty plan",
                &["plan"],
                Some("ghostty"),
                &[HistoryBadge::Held],
            ),
            (
                "is:sent is:draft is:sent",
                &[],
                None,
                &[HistoryBadge::Unconfirmed, HistoryBadge::Draft],
            ),
            ("is:nope app:", &["is:nope", "app:"], None, &[]),
            ("IS:PINNED", &[], None, &[HistoryBadge::Pinned]),
        ];
        for (input, words, app, badges) in cases {
            let f = parse(input);
            assert_eq!(f.text, *words, "{input:?} words");
            assert_eq!(f.app.as_deref(), *app, "{input:?} app");
            assert_eq!(f.badges, *badges, "{input:?} badges");
        }
    }
}
