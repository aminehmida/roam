# Homebrew formula

`roam.rb` is the template of the formula in the tap
[aminehmida/homebrew-tap](https://github.com/aminehmida/homebrew-tap). It
installs the prebuilt `roam` binary from a GitHub release on macOS (Apple
silicon, Intel) and Linux (x86_64, arm64):

```sh
brew install aminehmida/tap/roam
```

The release workflow fills its placeholders: `@@REPO@@` (from
`github.repository`), `@@VERSION@@` (the tag without `v`) and
`@@SHA256_<TARGET>@@` (from the `.sha256` files of the release).

## Cut a release

1. Set the version in the root `Cargo.toml` (`[workspace.package] version`),
   run `cargo build` so `Cargo.lock` follows, and commit.
2. Tag and push: `git tag v0.1.0 && git push origin v0.1.0`.
   The release workflow checks that the tag matches the `roam-cli` version,
   builds the four targets, and creates a GitHub release with
   `roam-<version>-<target>.tar.gz`, their `.sha256` files and `roam.rb`, the
   filled-in formula. 0.x versions are marked as pre-releases.
3. The tap's workflow copies `roam.rb` from the newest release to
   `Formula/roam.rb` every six hours. To publish it now:
   `gh workflow run update.yml --repo aminehmida/homebrew-tap`.
4. Check it:

   ```sh
   brew update
   brew upgrade roam   # or brew install aminehmida/tap/roam
   brew test roam
   ```

The tap needs no token: its own workflow pulls the formula, so the roam
repository never pushes to it. GitHub pauses scheduled workflows in a
repository without activity for 60 days; run it by hand (step 3) to restart it.

## Notes

- The formula's `test` runs `roam --version` and expects the version in the
  output.
- `roam setup` installs its own service for `roam daemon` (launchd on macOS, a
  systemd user unit on Linux); the formula's `service` block is an
  alternative for people who prefer `brew services`. Running both starts two
  daemons, and the second one finds the first one's socket and does not
  start.
