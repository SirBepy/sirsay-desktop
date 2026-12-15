# Releasing SirSay Desktop

A version tag builds the Windows installer on GitHub Actions and publishes a
GitHub Release. Installed copies see it under **Settings, About, Updates** and
install it only when you click. Nothing updates, closes or restarts SirSay on
its own, and an install is refused while a recording or meeting is running.

## Cut a release

1. Set the new version in `src-tauri/tauri.conf.json` (`"version"`), and the
   same number in `src-tauri/Cargo.toml` and `package.json`. Commit it.
2. Tag that commit and push only the tag:

   ```bash
   git tag v0.11.0
   git push origin v0.11.0
   ```

   Push that one tag. Never use `git push --tags`: a clone with the upstream
   remote also holds upstream's old tags.

   If GitHub does not start a run for the tag (it did not for v0.11.0 on this
   fork), start it by hand on that tag: `gh workflow run Release --ref v0.11.1`.

3. Open the **Release** run under the repository's Actions tab. It takes a
   while: the native speech library is built from scratch every time.
4. When it is green, the release lists the installer (`SirSay_<version>_x64-setup.exe`),
   its `.sig` signature and `latest.json`.

The workflow fails early, before building, when the tag differs from the version
in `tauri.conf.json` or when a signing secret is missing.

A tag with a dash (`v0.11.0-beta.1`) publishes a pre-release. The app only
reads the latest full release, so a pre-release is never offered.

## Update an installed SirSay

Settings, About, Updates, **Check for updates**. When a newer version exists the
button says **Install x.y.z** and the footer shows "Update available". The
download starts on the click, and the installer closes SirSay to replace it.
Open it again afterwards. If a dictation or meeting is recording, SirSay says
so and does nothing.

An installed copy older than the first release has no updater, so it needs one
manual install of the new installer. After that it updates itself on a click.

## The signing key

The updater refuses an installer that is not signed with the key whose public
half is in `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`). This is a
separate key from the Android signing key of SirSay Mobile.

- The private key and its password are the GitHub repository secrets
  `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. They
  are read only by the build step of `.github/workflows/release.yml`.
- A backup of both is on Google Drive in `Private`
  (`sirsay-desktop-updater-key.txt`), next to the mobile signing keystore.
- Nothing secret is in the repository. The repository is public.

**If the key is lost,** installed copies cannot verify a new installer. Make a
new key, put its public half in `tauri.conf.json`, release once, and install
that release by hand on each PC.

Make a new key and set the secrets:

```powershell
bunx tauri signer generate -w $env:TEMP\sirsay-updater.key
# Writes the key and a .pub beside it. Put the .pub text in tauri.conf.json.
gh secret set TAURI_SIGNING_PRIVATE_KEY -R SirBepy/sirsay-desktop < $env:TEMP\sirsay-updater.key
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD -R SirBepy/sirsay-desktop
```

Use the `gh` account `SirBepy`. Delete the temporary key file afterwards, after
backing it up outside the repository.

## Building the installer locally

`bun run tauri build` builds the installer without an update signature, which
is what a local build needs. Only the Release workflow turns update artifacts
on, through `src-tauri/tauri.release.conf.json`.

## Notes

- Windows x64 only. Other platforms are not published, so their builds do not
  offer updates.
- A portable install cannot update in place. The Update button then opens the
  releases page.
- The Nix package disables the updater with `HANDY_DISABLE_UPDATER=1`.
