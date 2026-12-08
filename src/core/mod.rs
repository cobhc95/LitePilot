/// The one app version: Cargo.toml's `version`. Shown in Settings, the uninstall entry and HTTP user agents.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub mod config;
pub mod attach;
pub mod backup;
pub mod compact;
pub mod copilot_key;
pub mod diag;
pub mod fix;
pub mod gsync;
pub mod history;
pub mod keys;
pub mod local;
pub mod mcp;
pub mod memory;
pub mod models;
pub mod need;
pub mod office;
pub mod protocol;
pub mod resident;
pub mod spend;
pub mod tidy;
pub mod tools;
pub mod update;
pub mod usage;
pub mod voice;

#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub role: String, // user | assistant | error | note (shown only, never sent) | summary (see compact)
    pub text: String,
}
impl Msg {
    pub fn new(role: &str, text: impl Into<String>) -> Self {
        Msg { role: role.into(), text: text.into() }
    }
}
