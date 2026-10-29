# Slaterun

An open-source agent runtime in one binary. Agents coordinate on a shared board, and every step is recorded in a hash-chained log you can watch, replay and test. See [product.md](docs/product.md) and [design.md](docs/design.md).

## Quick start

```sh
cargo install --path .
slaterun check agent.yaml        # trigger table and warnings
slaterun run agent.yaml          # live run, recorded to slaterun.db
slaterun replay <run-id>         # exact replay with zero outside calls
slaterun ui                      # http://127.0.0.1:7878
```

## Security (v0)

v0 has **no sandbox**. Shell tools, functions, scripts and MCP servers run with your user's permissions. `ask` approvals prompt on the terminal and deny when there is no terminal. The viewer listens on 127.0.0.1 only. An OS sandbox (Landlock and seccomp, or Seatbelt) arrives in v2.

License: Apache-2.0. Slaterun™ is a trademark of the Slaterun project owner. The license covers the code, not the name or logo.
