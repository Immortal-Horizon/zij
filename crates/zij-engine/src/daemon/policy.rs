//! Permission-mode parsing shared by daemon-owned runtime operations.

pub(super) fn client_mode(mode: &str) -> Result<neurust_core::permission::Mode, String> {
    match mode {
        "terminal" => Ok(neurust_core::permission::Mode::Prompt),
        "deny" => Ok(neurust_core::permission::Mode::DenyAll),
        "auto" => Ok(neurust_core::permission::Mode::AutoAccept),
        "bypass" => Ok(neurust_core::permission::Mode::Bypass),
        other => Err(format!("unknown daemon client mode `{other}`")),
    }
}

pub(super) fn session_mode(mode: &str) -> Result<neurust_core::permission::Mode, String> {
    match mode {
        "prompt" => Ok(neurust_core::permission::Mode::Prompt),
        "auto_accept" => Ok(neurust_core::permission::Mode::AutoAccept),
        "deny_all" => Ok(neurust_core::permission::Mode::DenyAll),
        "bypass" => Ok(neurust_core::permission::Mode::Bypass),
        other => Err(format!("unknown session permission mode `{other}`")),
    }
}
