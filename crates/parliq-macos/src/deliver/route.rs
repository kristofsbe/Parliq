//! Paste route selection (06 step 3): `ToPid` by default, `Hid` only for a target
//! bundle/layout combination qualified by the S10 fixture table
//! (`bench/spikes/s10-s11.json`, 06 · Route fixture table). The route is a pre-post
//! decision; the other route is never tried once either call may have started.

use parliq_deliver::PasteRoute;

/// `(bundle id, input source id or "*")` pairs that S10 qualified for `Hid`
/// because `ToPid` failed there and `Hid` landed exact text.
const HID_QUALIFIED: &[(&str, &str)] = &[];

/// The route for the frozen target's bundle and the chord's input source.
pub fn route_for(bundle: Option<&str>, source_id: &str) -> PasteRoute {
    let qualified = bundle.is_some_and(|b| {
        HID_QUALIFIED
            .iter()
            .any(|(qb, ql)| *qb == b && (*ql == "*" || *ql == source_id))
    });
    if qualified {
        PasteRoute::Hid
    } else {
        PasteRoute::ToPid
    }
}
