class Farsite < Formula
  desc "Agent-first Rust browser automation CLI with semantic perception and diffs"
  homepage "https://github.com/forge18/farsite"
  version "0.1.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/forge18/farsite/releases/download/v#{version}/farsite-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_SHA256_MACOS_ARM64"
    end
    on_intel do
      url "https://github.com/forge18/farsite/releases/download/v#{version}/farsite-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_SHA256_MACOS_X86_64"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/forge18/farsite/releases/download/v#{version}/farsite-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_LINUX_ARM64"
    end
    on_intel do
      url "https://github.com/forge18/farsite/releases/download/v#{version}/farsite-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_LINUX_X86_64"
    end
  end

  def install
    bin.install "farsite"
    pkgshare.install "SKILL.md" if File.exist?("SKILL.md")
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/farsite --version")
  end
end
