class FarsiteGame < Formula
  desc "Agent-first zero-injection runtime CLI for game engines and frameworks"
  homepage "https://forge18.github.io/farsite/"
  version "0.2.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/forge18/farsite/releases/download/farsite-game-v#{version}/farsite-game-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_SHA256_MACOS_ARM64"
    end
    on_intel do
      url "https://github.com/forge18/farsite/releases/download/farsite-game-v#{version}/farsite-game-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_SHA256_MACOS_X86_64"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/forge18/farsite/releases/download/farsite-game-v#{version}/farsite-game-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_LINUX_ARM64"
    end
    on_intel do
      url "https://github.com/forge18/farsite/releases/download/farsite-game-v#{version}/farsite-game-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_LINUX_X86_64"
    end
  end

  def install
    bin.install "farsite-game"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/farsite-game --version")
  end
end
