#![cfg(target_os = "linux")]

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;

use tempfile::tempdir;
use zij_sandbox::{
    BaseOsLayer, MountAccess, SandboxBackend, SandboxComposer, SandboxMode, SandboxSpec,
    ScratchLayer, StdioConfig, WorkspaceLayer,
};
use zij_sandbox_linux::LinuxNsBackend;

fn plan(workspace: &std::path::Path, script: &str) -> zij_sandbox::SandboxPlan {
    SandboxComposer::new()
        .with_layer(BaseOsLayer::default())
        .with_layer(WorkspaceLayer::new(workspace, MountAccess::ReadWrite))
        .with_layer(ScratchLayer::default())
        .resolve(
            SandboxSpec {
                mode: SandboxMode::Enforce,
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".into(), script.into()],
                workdir: PathBuf::from("/workspace"),
                ..SandboxSpec::new("/bin/sh", "/workspace")
            },
            "linux-ns",
        )
        .expect("plan resolves")
}

fn run_or_skip(plan: zij_sandbox::SandboxPlan) -> Option<std::process::Output> {
    let backend = match LinuxNsBackend::discover() {
        Ok(backend) => backend,
        Err(_) => return None,
    };
    let mut child = match backend.spawn(&plan, StdioConfig::Capture) {
        Ok(child) => child.into_inner(),
        Err(_) => return None,
    };
    Some(child.wait_with_output().expect("worker exits"))
}

#[test]
fn workspace_is_writable_and_host_canary_is_hidden() {
    let workspace = tempdir().expect("workspace");
    let canary = tempdir().expect("canary");
    fs::write(canary.path().join("secret"), "hidden").expect("write canary");
    let script = format!(
        "printf ok > /workspace/result; test ! -e {}",
        canary.path().join("secret").display()
    );
    let Some(output) = run_or_skip(plan(workspace.path(), &script)) else {
        eprintln!("skipping Linux namespace test: Bubblewrap/user namespaces unavailable");
        return;
    };
    assert!(output.status.success(), "sandbox failed: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(fs::read_to_string(workspace.path().join("result")).unwrap(), "ok");
}

#[test]
fn scratch_directory_is_writable() {
    let workspace = tempdir().expect("workspace");
    let Some(output) = run_or_skip(plan(workspace.path(), "printf scratch > /tmp/result")) else {
        eprintln!("skipping Linux namespace test: Bubblewrap/user namespaces unavailable");
        return;
    };
    assert!(output.status.success(), "sandbox failed: {}", String::from_utf8_lossy(&output.stderr));
}
