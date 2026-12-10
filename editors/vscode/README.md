# aisloprust for VS Code

The extension runs the installed Rust CLI, displays its JSON findings in the
editor, and shows the latest scan score on the status bar. It uses the project
configuration and the same analyzers as `aisloprust scan`.

Install the CLI with `cargo install --path /path/to/aisloprust --locked`. The
extension finds it on PATH or reads the user-level `aisloprust.path` setting.

Build the host adapter with `npm ci && npm run compile` in this directory. Open
this directory in VS Code and start the extension development host. The extension
runs only in trusted workspaces.
