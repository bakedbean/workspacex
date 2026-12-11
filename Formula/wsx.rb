class Wsx < Formula
  desc "Terminal UI for managing coding agent sessions in git worktrees"
  homepage "https://github.com/bakedbean/workspacex"
  version "0.2.0"
  license "MIT"

  # The checksums below are placeholders until the first tagged release.
  # The `homebrew` job in .github/workflows/release.yml rewrites the version,
  # the urls, and every sha256 through scripts/update-homebrew-formula.sh,
  # then opens a pull request with the result.
  on_macos do
    on_arm do
      url "https://github.com/bakedbean/workspacex/releases/download/v0.2.0/wsx-0.2.0-aarch64-apple-darwin.tar.gz"
      sha256 "40410ce39a7ee10a67d9657f705e08f9848c63bffd334dd6f99e8f0644c06762"
    end
    on_intel do
      url "https://github.com/bakedbean/workspacex/releases/download/v0.2.0/wsx-0.2.0-x86_64-apple-darwin.tar.gz"
      sha256 "bf09e1106870127dfb17f6a2b733ac41bcf538a6add2a076139d9c09c88be040"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/bakedbean/workspacex/releases/download/v0.2.0/wsx-0.2.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "cd813bf482e957492c69b674a34b68b407a9196ccf18e7910716d3750a32e45c"
    end
    on_intel do
      url "https://github.com/bakedbean/workspacex/releases/download/v0.2.0/wsx-0.2.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "476624cfec4df989a66f7b0e3d0a27dcbc5cfb031bb8870e0cbccf9d7c5ee049"
    end
  end

  def install
    bin.install "wsx"
  end

  # wsx shells out to `git` and drives git worktrees, so git is a hard
  # runtime requirement. It is not declared as a dependency because macOS
  # ships git and Homebrew itself needs it on Linux, so it is always
  # present. The same reasoning is why lazygit and jj do not declare it.
  def caveats
    <<~EOS
      wsx needs `git` on your PATH.

      wsx reads pull request state through the GitHub CLI. Install it to see
      PR numbers and review marks on the dashboard:
        brew install gh
    EOS
  end

  test do
    assert_match "wsx #{version}", shell_output("#{bin}/wsx --version")
  end
end
