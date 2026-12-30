# Zij Agent TypeScript protocol client

This directory contains a deliberately small, engine-free TypeScript client for
the local daemon protocol described in [`../v1.md`](../v1.md). It uses Node's
local `net` transport, so the endpoint is a Unix socket path on Unix and a
named-pipe path such as `\\\\.\\pipe\\zij-agent` on Windows.

The client opens one connection per ordinary request, validates the length-
prefixed JSON envelope, rejects oversized or malformed frames, and exposes
`health()` and `sessions(workspace, limit)` helpers. It does not start a daemon,
select an endpoint, or import Zij's engine, database, or sandbox crates. Hosts
should resolve and authorize the endpoint before constructing `ZijDaemonClient`.

The files are source-only so consumers can copy them into an existing Node or
TypeScript application without pulling a package manager into the daemon
protocol contract. Compile with a Node-compatible TypeScript configuration that
uses ES modules and `moduleResolution: "NodeNext"`.
