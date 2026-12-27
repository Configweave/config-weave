# Contributing to config-weave

Read [CLAUDE.md](CLAUDE.md) for the project layout, design references and
conventions for resources and host modules.

## From branch to merge

1. Create a branch from the latest `next`.
2. Use conventional commit subjects such as `fix(engine): cancel pending waits`.
   Mark a breaking change with `!` before the colon, as in
   `feat(cli)!: rename the output flag`. Release CI derives the version
   from commit subjects since the last tag.
3. Run the full check on the commit you want reviewed. Open a pull request
   from your branch into `next`.
4. Before merging `next` into `main`, create a `release/**` branch from
   `next` and push it to GitHub, or run the CI workflow manually on `next`.
   Pushes to `next` and pull requests do not trigger CI. Wait for the
   GitHub checks to pass on the commit you plan to merge.

## Full check

From the repository root on a machine with the tools, run

```sh
just ci::check
```

Install `just` and `rustup` to use the toolchain in `rust-toolchain.toml`.
Update the pin and the build machine's Rust version in the same change.
The Windows check also needs the Rust target
(`rustup target add x86_64-pc-windows-gnu`) and the C compiler
`x86_64-w64-mingw32-gcc` (Debian and Ubuntu package
`gcc-mingw-w64-x86-64`). See [.just/shared.just](.just/shared.just).

[The check](.just/ci/mod.just) runs the same four recipes as
[GitHub CI](.github/workflows/ci.yml). You can run each separately while
developing.

| Command | Coverage |
| --- | --- |
| `just ci::lint` | Clippy on all host targets, with warnings treated as errors |
| `just ci::windows` | Clippy compiles and lints Windows code, including tests, without linking or running it |
| `just ci::fmt-check` | Rust formatting |
| `just ci::test` | Host-independent tests for the CLI and the separate `weave-docjson` crate |

The vmlab suites run separately. Every `config-weave test` run needs vmlab
and KVM. Image tests boot an OCI image in a micro-VM. See the
[justfile](justfile) for cross and template requirements.

## Releases

To publish a release, the head commit pushed to `main` must carry the
trailer `pre-release: true` for `vX.Y.Z-alpha` or `release: true` for
`vX.Y.Z`. When squashing a release pull request, include the trailer in
the squash commit. CI runs `just release` to cross-build Linux and Windows
binaries and generate checksums, then tags and publishes the GitHub release.
