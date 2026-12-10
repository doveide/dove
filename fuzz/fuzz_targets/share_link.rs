//! Text someone pastes to join a Live Share session (`dove_share::parse_link`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let Some(ticket) = dove_share::parse_link(text) else { return };
    // The ticket found in a paste is found again on its own and in the link
    // dove makes of it.
    assert_eq!(dove_share::parse_link(&ticket).as_deref(), Some(ticket.as_str()));
    assert_eq!(dove_share::parse_link(&format!("dove://join/{ticket}")).as_deref(), Some(ticket.as_str()));
});
