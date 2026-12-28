#!/usr/bin/env bash
set -euo pipefail
runner=$(id -un)
uid=$(id -u)
case "$1" in
  bubblewrap)
    for test in bubblewrap_worker_enforces_workspace_and_cgroup_limits_and_reaps_descendants \
                bubblewrap_worker_is_killed_when_memory_limit_is_exceeded \
                orphaned_worker_cgroup_is_killed_after_owner_death; do
      sudo systemd-run --wait --pipe --collect --uid="$uid" --property=Delegate=yes \
        --working-directory="$PWD" --setenv=HOME="$HOME" --setenv=PATH="$PATH" \
        --setenv=RUSTFLAGS="$RUSTFLAGS" --setenv=CARGO_PROFILE_DEV_DEBUG=0 \
        /bin/sh .github/scripts/ignored-test.sh zij-sandbox-linux --lib "backend::tests::$test"
    done
    sudo systemd-run --wait --pipe --collect --uid="$uid" --property=Delegate=yes \
      --working-directory="$PWD" --setenv=HOME="$HOME" --setenv=PATH="$PATH" \
      --setenv=RUSTFLAGS="$RUSTFLAGS" --setenv=CARGO_PROFILE_DEV_DEBUG=0 \
      /bin/sh .github/scripts/ignored-test.sh zij-engine --lib \
      worker_executor::tests::sandboxed_repo_context_cannot_read_external_worktree_gitdir
    ;;
  podman)
    bash .github/scripts/static-proxy.sh target/debug
    for kind in subuid subgid; do
      if ! awk -F: -v user="$runner" -v id="$uid" '$1 == user || $1 == id { found=1 } END { exit !found }' "/etc/$kind"; then
        sudo usermod "--add-${kind}s" 100000-165535 "$runner"
      fi
    done
    sudo loginctl enable-linger "$runner"
    sudo systemctl start "user@$uid.service"
    export XDG_RUNTIME_DIR="/run/user/$uid"
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
    systemd-run --user --wait --pipe --collect --property=Delegate=yes \
      --working-directory="$PWD" --setenv=HOME="$HOME" --setenv=PATH="$PATH" \
      --setenv=RUSTFLAGS="$RUSTFLAGS" --setenv=CARGO_PROFILE_DEV_DEBUG=0 \
      --setenv=RUNNER_TEMP="$RUNNER_TEMP" --setenv=XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
      --setenv=DBUS_SESSION_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" \
      /bin/bash .github/scripts/podman-sandbox-integration.sh
    ;;
  *) exit 2 ;;
esac
