# Publishing Orbit for Windows

## One-time setup

1. Push the workflow and scripts to the default branch before tagging. Make the repository public and enable GitHub Actions. Allow the workflow's contents write permission to commit `bucket/orbit-download-manager.json` on the default branch. If branch rules require a PR, the Scoop write will fail.
2. For automatic WinGet submission, fork [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs) into your personal account as `winget-pkgs`. As the fork owner, [generate a classic token](https://github.com/settings/tokens/new) with an expiration and only the `public_repo` scope. In [Orbit’s Actions secrets](https://github.com/mthlpbs/Orbit-Download-Manager/settings/secrets/actions), select **New repository secret**, name it `WINGET_TOKEN`, paste the token into **Secret**, and select **Add secret**. This grants write access to public repos the account can modify. Use a dedicated account if possible. Only trusted maintainers should publish releases or modify the workflow.
3. Optionally set the Actions variable `ORBIT_RELEASE_PUBLIC_KEY` to the ASCII-armored public update key. Keep signing keys private. Automated builds are unsigned and omit bundled browser extensions. In-app automatic installation requires a signed checksum file and a matching embedded key.

## Publish a stable release

Create a GitHub release with a real date tag such as `26.12.23` on the desired commit. Drafts and prereleases are skipped.

- **Empty release** â€” Publish with no assets to build x64, ARM64 and x86 desktop installers, portable ZIPs and plain ZIPs in parallel. Actions sets the version from the tag in each checkout and uploads the packages and a combined SHA256SUMS.txt. Assets appear after the build. Use this mode only when the published release allows uploads.
- **Prebuilt release** â€” For signed builds, bundled extensions or immutable releases, upload all files to a draft before publishing. Include at least the x64 setup EXE and portable ZIP from the packaging script and SHA256SUMS.txt. List each additional architecture's installer and portable ZIP together. Use lowercase SHA-256, two spaces and the exact filename per line. The workflow checks file hashes against the list. It does not verify OpenPGP signatures.

Scoop uses this repository as a custom bucket and persists the portable data directory. The workflow uploads the three WinGet manifests as a run artifact named `winget-<tag>`. With `WINGET_TOKEN` configured it also opens a pull request for the Inno Setup installers. Without the secret it warns that submission is pending. After adding the secret, dispatch the workflow again with the original tag. Invalid credentials and submission errors still fail the run. Monitor Actions and the linked Microsoft PR for validation results.

## Recovery

Use **Actions â†’ Publish Windows release â†’ Run workflow** on the default branch with the original tag. Any attached asset selects prebuilt mode, so complete partial uploads first. Existing or newer Scoop versions, merged WinGet versions and open submission PRs are skipped. Review a conflicting fork branch manually. Publish changed binaries under a new date tag.

Run `node --test tools/release/packages.test.mjs` with Node 22 or later to check manifest generation and retry handling offline.
