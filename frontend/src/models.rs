use serde::{Deserialize, Serialize};

/// Generates a random 16-character alphanumeric ID
pub fn generate_id() -> String {
    use js_sys::Math;
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut result = String::with_capacity(16);
    for _ in 0..16 {
        let idx = (Math::random() * CHARS.len() as f64) as usize;
        result.push(CHARS[idx] as char);
    }
    result
}

/// Whether a card follows its file on the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FollowState {
    /// An ordinary, locally editable card.
    #[default]
    Off,
    /// Following its own `server_path`.
    Direct,
    /// Following because a followed server directory contains it.
    ViaDir,
}

/// A server copy of a followed contract that failed validation. It is kept
/// beside the card's `content` (the last good version) rather than in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingServerCopy {
    /// The raw server text
    pub text: String,
    /// Why it is invalid
    pub err: String,
}
