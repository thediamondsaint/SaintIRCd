# SaintIRCd repository guide

- Keep the daemon loopback-only until public listening is explicitly in scope. The public GitHub Pages website is not a hosted IRC server.
- Every user-visible protocol or milestone change should update `README.md` and the corresponding “On the wire” or “Build log” section in `docs/index.html` in the same change. Only mark behavior shipped when an appropriate test passes.
- Keep `docs/irc-protocol.md` and `docs/irc-interop.md` aligned when command semantics or client compatibility targets change. The bundled RFC text files are unmodified references, not project-authored docs.
- Keep the canonical mascot at `docs/assets/halo-daemon.svg`; the README and website share it. Keep Pages assets relative to `docs/index.html` so they work under the repository subpath.
- Before shipping code, run `cargo fmt -- --check`, `cargo test --locked`, and `cargo clippy --locked --all-targets -- -D warnings`. After pushing a page update to `main`, verify the public page and mascot served by GitHub Pages.
