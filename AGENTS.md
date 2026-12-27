# MyCodex authentication core

For authentication backend version bumps, cloud builds, GitHub releases, GitCode mirroring, or updating frontend package pins, read [the release guide](docs/mycodex-auth-release.md) first. It covers build inputs and verification. Running publication commands requires an explicit release request; a documentation or code change alone does not authorize publication.

MCP for MyCodex lives in `src-tauri/src/mycodex_host/gui_mcp.rs` and `mcp_live.rs`. The clients' configuration files are the latest truth: `mcp_live::adopt` takes their changes into the database before every MCP list and write, Codex in full and other applications for membership only. Other applications are managed only after the user allows each one, and only one MyCodex store per machine may manage them.
