// Compile the production entry point and proxy without linking the desktop stack into musl.
#[cfg(target_os = "linux")]
#[path = "../zij-engine/src/container_proxy.rs"]
mod container_proxy;

#[cfg(target_os = "linux")]
mod zij {
    pub(crate) use super::container_proxy::run_stdio as run_container_proxy_stdio;
}

include!("../zij/src/bin/sandbox_proxy.rs");
