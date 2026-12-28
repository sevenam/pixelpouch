# Packaging and releases

[`release.yml`](../.github/workflows/release.yml) builds the installers. When a version tag is pushed it also publishes them as a [GitHub release](https://github.com/sevenam/pixelpouch/releases), with checksums and notes made from the merged pull requests. For pull requests that change the packaging, and when started by hand under **Actions**, it only keeps them with the run.

| System | Files | |
| --- | --- | --- |
| Windows 10 and later, x64 | `.msi` | Installs for the current user, without administrator rights |
| macOS 12 and later | `.dmg` | One app for Intel and Apple silicon |
| Linux, x64, glibc 2.39 or later (Ubuntu 24.04, Debian 13, Fedora 40, …) | `.deb`, `.AppImage` | |

## Making a release

1. Set `version` under `[workspace.package]` in `Cargo.toml`, run `cargo update --workspace`, and merge that. A version like `1.2.0-rc.1` makes a pre-release, which the app doesn't offer as an update.
2. Tag the merge commit and push the tag. It has to be the version with a `v` in front.

   ```sh
   git switch main && git pull
   git tag v1.2.0
   git push origin v1.2.0
   ```

The release appears once every installer was built and has been installed, started and removed on a CI machine. If something fails there is no release: fix it, delete the tag (`git push --delete origin v1.2.0; git tag -d v1.2.0`) and tag again.

## Signing

Without the following, everything still works, but the installers are unsigned: Windows shows a SmartScreen warning, and macOS refuses to open the app until it is allowed under **System Settings › Privacy & Security**.

Create an [environment](https://github.com/sevenam/pixelpouch/settings/environments) called `release`, limit it to tags matching `v*`, and add these to it. They are used for version tags only.

### macOS

Needs a membership of the [Apple Developer Program](https://developer.apple.com/programs/). These are all secrets:

| Secret | |
| --- | --- |
| `MACOS_CERTIFICATE` | A *Developer ID Application* certificate with its private key, exported from Keychain Access as `.p12` and then `base64 -i certificate.p12` |
| `MACOS_CERTIFICATE_PASSWORD` | The password chosen for that export |
| `APPLE_API_KEY` | The contents of a `.p8` key from App Store Connect › Users and Access › Integrations, for notarising |
| `APPLE_API_KEY_ID`, `APPLE_API_ISSUER_ID` | Shown next to that key |

Screen recording needs no entitlement, and has no usage text to put in `Info.plist`: the app explains it itself (`screen_access.rs`). macOS ties that permission to the signature. With an ad-hoc one that changes with every build, so people have to allow each new version again; with a certificate they don't.

### Windows

Uses [Azure Artifact Signing](https://azure.microsoft.com/products/artifact-signing), which is open to organisations in the USA, Canada, the EU and the UK, and to individuals in the USA and Canada. Give an app registration the role *Artifact Signing Certificate Profile Signer*, and a federated credential for this repository's `release` environment. These are variables, not secrets:

`AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`, `AZURE_SIGNING_ENDPOINT` (such as `https://weu.codesigning.azure.net/`), `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE`

SmartScreen also warns about signed programs until enough people have installed them.

An alternative for open source projects is the free [SignPath Foundation](https://signpath.org). It only takes projects that have a release already, and would need other steps in the workflow.

## winget

Each run writes a manifest for the [Windows Package Manager](https://learn.microsoft.com/windows/package-manager/) and keeps it as `winget-manifest`. After a release, download that from the run and submit it from Windows:

```powershell
winget install Microsoft.WingetCreate
wingetcreate submit --token <a GitHub token> <folder with the manifest>
```

## Names

The name of the app, its identifiers and the publisher are in [`app.env`](app.env), for all of the packaging. The version and the address of the repository come from `Cargo.toml`. Changing the identifiers after a release has consequences:

- `MSI_UPGRADE_CODE` must stay the same forever, also under a new name, or Windows installs the new version next to the old one.
- `APP_ID` is how macOS remembers permissions such as screen recording, so people have to give those again.
- `APP_BIN` is the name of the Debian package. A new one has to declare that it replaces the old one.
- `WINGET_ID` can't be changed, only added anew.

## Trying it locally

After `cargo build --release -p pixelpouch-app -p pixelpouch-cli`, `linux/build.sh` or `windows/build.sh` (in Git Bash) puts the packages in `target/dist`; `macos/build.sh` builds the app too. The `test` scripts install and remove the app, so they are best left to CI.

The icons in `assets/icon`, `assets/logo.png` and `assets/logo-small.png` are made from the SVGs by `assets/icon/make.sh`.
