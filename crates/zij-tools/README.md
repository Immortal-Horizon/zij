# zij-tools

Zij Agent's tool implementations and their worker protocol live here. This
crate owns workspace file tools, shell, web fetch and search, and the worker
runtime and transports those tools use. Container execution is intentionally
not part of the active product surface. Neurust
provides the host-neutral tool and worker contracts; it does not own these
product implementations.
