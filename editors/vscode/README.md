# slopdetector for VS Code

The extension runs the installed `slopdetector` CLI, displays its JSON findings
in the editor, and shows the latest scan score on the status bar. It uses the
project configuration and the same analyzers as `slopdetector scan`.

Install the CLI with `cargo install --path /path/to/slopdetector --locked`. The
extension finds it on PATH or reads the user-level `slopdetector.path` setting.

Build the host adapter with `npm ci && npm run compile` in this directory. Open
this directory in VS Code and start the extension development host. The extension
runs only in trusted workspaces.
