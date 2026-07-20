//! Deterministic `from_agent` name → ratatui `Color` mapping for the room pane.
//!
//! Why sum-of-bytes % 8 and not a real hash (SipHash/FNV/etc): stability
//! matters more than distribution at this cardinality — a team roster is
//! 2-8 agents, and the same handful of names repeat in every message, so a
//! cryptographic hash would just add a dependency without a visible benefit.
use ratatui::style::Color;

/// Bright, readable-on-dark-bg colors only; the dim/gray tones are reserved
/// for timestamps and `to_agent` so agent color never collides with chrome.
const PALETTE: [Color; 8] = [
    Color::Cyan,
    Color::Yellow,
    Color::Green,
    Color::Magenta,
    Color::Blue,
    Color::LightRed,
    Color::LightBlue,
    Color::LightGreen,
];

pub fn agent_color(name: &str) -> Color {
    let sum: u32 = name.bytes().map(u32::from).sum();
    PALETTE[(sum % PALETTE.len() as u32) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_name_always_maps_to_the_same_color() {
        assert_eq!(agent_color("claude-main"), agent_color("claude-main"));
        assert_eq!(agent_color("codex-worker"), agent_color("codex-worker"));
    }

    #[test]
    fn formula_matches_sum_of_bytes_mod_palette_len() {
        // "ab" = 97 + 98 = 195, 195 % 8 = 3 -> Magenta.
        assert_eq!(agent_color("ab"), Color::Magenta);
        // "a" = 97, 97 % 8 = 1 -> Yellow.
        assert_eq!(agent_color("a"), Color::Yellow);
    }
}
