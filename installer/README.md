# Releases

1. Raise `version` in `Cargo.toml` and run `cargo check`, which updates `Cargo.lock`.
2. Describe what changed in `release-notes.md`. Commit, then push a tag such as `v0.1.0`.
3. GitHub builds the setup file and makes a **draft** release with its checksum. Install it, look at it, then publish the draft.

To build it here:

```powershell
.\installer\build.ps1 -InnoSetup "C:\path\to\Inno Setup\ISCC.exe"
```

`-Trial` makes a setup for tests. It needs no administrator and leaves the search service alone.

## Signing

Not set up yet. The plan is [SignPath Foundation](https://signpath.org/terms), which is free for open source:

1. Apply with this repository. They need a published release, a code signing policy on the project's page, and multi-factor sign-in for everyone who can release.
2. In `.github/workflows/release.yml`, sign both programs after `-Only programs`, and the setup file after `-Only setup`.
3. Say in the README who signs, in the words that SignPath asks for.
