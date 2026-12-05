# MediaCave handoff

The current handoff is in the shared memory, not in this file.
Read it with `handoff_read` and the project name `BuiMediaCave`.
For the released versions, see the [GitHub releases](https://github.com/ntmb-fb/MediaCave/releases).

## Rules that stay

- Do not connect to the NAS over SSH. Use the NAS web endpoints for checks.
- The user installs and updates the container on the NAS.
- Keep API keys out of the chat, the handoff and the test output.
- Commit, push or release only when the user asks.

## Release steps

1. Change the version in `Cargo.toml`, `Cargo.lock`, `launchers/androidtv/app/build.gradle.kts`, `launchers/webos/appinfo.json` and the image tag example in `docs/INSTALL.md`.
2. Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked`.
3. Run the Python suites in `tests/` against `target/debug/bui-media-cave`.
4. Push `main` and wait for the **Test MediaCave** workflow to pass.
5. Push an annotated tag `vX.Y.Z`. The **Release Intel NAS build** workflow publishes the GitHub release and the Docker Hub image `ntmb/mediacave`.

For how to install and use MediaCave, see [docs/INSTALL.md](docs/INSTALL.md) and [docs/USAGE.md](docs/USAGE.md).
For how it works inside, see [docs/TECHNICAL.md](docs/TECHNICAL.md).
