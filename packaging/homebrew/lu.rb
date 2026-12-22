# Homebrew formula for Lu (copy to lu-lang-org/homebrew-tap as Formula/lu.rb).
# Install: brew install lu-lang-org/tap/lu

class Lu < Formula
  desc "Self-hosted, memory-safe systems and AI-agent programming language"
  homepage "https://github.com/lu-lang-org/lu"
  version "0.50.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/lu-lang-org/lu/releases/download/v#{version}/lu-darwin-arm64.tar.gz"
    else
      url "https://github.com/lu-lang-org/lu/releases/download/v#{version}/lu-darwin-x86_64.tar.gz"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/lu-lang-org/lu/releases/download/v#{version}/lu-linux-arm64.tar.gz"
    else
      url "https://github.com/lu-lang-org/lu/releases/download/v#{version}/lu-linux-x86_64.tar.gz"
    end
  end

  head "https://github.com/lu-lang-org/lu.git", branch: "main"

  def install
    if build.head?
      system ENV.cc, "-std=gnu11", "-O2", "-pthread", "-w", "bootstrap/lu.c", "-lm", "-o", "lu"
    end
    bin.install "lu"
  end

  test do
    assert_match "lu ", shell_output("#{bin}/lu --version")
  end
end
