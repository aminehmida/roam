# Homebrew formula TEMPLATE for roam. It installs the prebuilt release binary.
#
# This file is not used by Homebrew directly. The release workflow
# (.github/workflows/release.yml) fills the @@...@@ placeholders and attaches
# the result to the release as roam.rb; the tap (aminehmida/homebrew-tap)
# copies it to Formula/roam.rb. See packaging/homebrew/README.md.
#
#   @@REPO@@                        GitHub "<owner>/<repo>" of roam
#   @@VERSION@@                     release version without the "v" (0.1.0)
#   @@SHA256_<TARGET>@@             sha256 of roam-<version>-<target>.tar.gz
class Roam < Formula
  desc "Move folders between machines with their tool profiles and agent sessions"
  homepage "https://github.com/@@REPO@@"
  version "@@VERSION@@"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/@@REPO@@/releases/download/v@@VERSION@@/roam-@@VERSION@@-aarch64-apple-darwin.tar.gz"
      sha256 "@@SHA256_AARCH64_APPLE_DARWIN@@"
    end
    on_intel do
      url "https://github.com/@@REPO@@/releases/download/v@@VERSION@@/roam-@@VERSION@@-x86_64-apple-darwin.tar.gz"
      sha256 "@@SHA256_X86_64_APPLE_DARWIN@@"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/@@REPO@@/releases/download/v@@VERSION@@/roam-@@VERSION@@-aarch64-unknown-linux-musl.tar.gz"
      sha256 "@@SHA256_AARCH64_UNKNOWN_LINUX_MUSL@@"
    end
    on_intel do
      url "https://github.com/@@REPO@@/releases/download/v@@VERSION@@/roam-@@VERSION@@-x86_64-unknown-linux-musl.tar.gz"
      sha256 "@@SHA256_X86_64_UNKNOWN_LINUX_MUSL@@"
    end
  end

  def install
    bin.install "roam"
  end

  service do
    run [opt_bin/"roam", "daemon"]
    keep_alive true
    log_path var/"log/roam.log"
    error_log_path var/"log/roam.log"
  end

  def caveats
    <<~EOS
      roam controls an existing Syncthing install over its REST API.
      Install and start Syncthing first if you don't have it, for example:
        brew install syncthing && brew services start syncthing

      Then set up this machine:
        roam setup

      and add the shell hook to ~/.zshrc (use `bash` in ~/.bashrc):
        eval "$(roam hook zsh)"

      `roam setup` installs its own login service that runs `roam daemon`
      (launchd on macOS, a systemd user unit on Linux).
      Use either that or `brew services start roam`, not both.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/roam --version")
  end
end
