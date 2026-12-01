# macOS distribution

Version 0.2.5 uses the same project certificate as 0.2.4. Dispatch `macos` or
`all` as the repository owner. The job extracts each ZIP, verifies the pinned
certificate and starts the extracted app before recording its checksum.
First-launch instructions are in [the release notes](releases/0.2.5.md).

Before replacing an installed app, VideoDock prepares a signed recovery copy and a
profile snapshot alongside it. A temporary per-user LaunchAgent opens that copy at
the next login if the update was interrupted. A normal app launch also checks for
an unfinished transaction. A successful update or rollback removes the agent.
If the profile changed after the snapshot, recovery preserves both bundles, the
live profile and the snapshot for inspection and ends automatic retries for that
archive. To inspect the old state separately, copy the previous signed app and
the entire saved `profile` directory into a new folder. Launch that copy's
`Contents/MacOS/VideoDock` with `VIDEODOCK_DATA_DIR` set to the copied profile.
The active profile stays at its original path.

For a Developer ID release, run `Native build verification` with
`platform=macos-release` as the repository owner for public Intel and Apple
Silicon packages.

Configure these GitHub Actions values before dispatch:

| Type | Name | Value |
| --- | --- | --- |
| Variable | `VIDEODOCK_MACOS_TEAM_ID` | The 10-character Apple Developer Team ID |
| Secret | `VIDEODOCK_MACOS_DEVELOPER_CERTIFICATE` | Base64-encoded Developer ID Application `.p12` with its private key |
| Secret | `VIDEODOCK_MACOS_DEVELOPER_CERT_PASSWORD` | Password for that `.p12` |
| Secret | `VIDEODOCK_NOTARY_KEY` | Base64-encoded App Store Connect team API key `.p8` |
| Secret | `VIDEODOCK_NOTARY_KEY_ID` | The team API key ID |
| Secret | `VIDEODOCK_NOTARY_ISSUER` | The team API issuer UUID |

Keep the existing QA signing secrets: the packaging job stages the existing
bundle before replacing its signatures with Developer ID, Hardened Runtime,
and secure timestamps. It then exercises the Developer ID package, submits it
to Apple, staples the accepted ticket, and checks the signed app again after
extracting the exact public ZIP. Pass that run ID to the publisher; the publisher
requires both architecture checks and verifies the ZIP checksums before upload.
For a rejected submission, use `xcrun notarytool log <submission-id>` with the
same team credentials.

Install the first Developer ID release manually over 0.2.4: its existing
updater trusts only the old self-signed certificate. Replacing `VideoDock.app`
does not require deleting the profile or downloads. Subsequent Developer ID
releases use the same bundle ID and Apple Team ID for updates, so a renewed
certificate from that team does not require another manual migration.
