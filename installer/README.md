# Releases

1. Raise `version` in `Cargo.toml` and run `cargo check`, which updates `Cargo.lock`.
2. Describe what changed in `release-notes.md`. Commit, then push a tag such as `v0.1.0`.
3. GitHub builds the setup file and makes a **draft** release with its checksum. Install it, look at it, then publish the draft.

The draft has `GGBrowser-Setup.exe`, and `update.txt`, by which installed versions recognise it. The Linux package follows about ten minutes later, so wait for it before publishing. Pushing the tag again replaces a draft, but nothing public.

## The key for updates

Installed versions only accept an `update.txt` that is signed with our key. `update-key.txt` is its public half. The secret half is a secret of the repository, `GGB_UPDATE_KEY` (Settings, Secrets and variables, Actions).

- **Keep a copy of the secret half offline.** Without it, nobody can update the versions that people have.
- If someone else gets it, they still need to be able to publish a release here. Make a new one with `new-update-key.ps1` then, and tell people to install the next version by hand.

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
