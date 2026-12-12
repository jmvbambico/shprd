# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.7"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.7/shprd-0.1.7-aarch64-apple-darwin.tar.gz"
      sha256 "985c12cfd5abff214dd947175b6fe1348f38c3931deb582046c48e99f6d660a2"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.7/shprd-0.1.7-x86_64-apple-darwin.tar.gz"
      sha256 "b33e51dbf102032719c8cdae85ca38eb870e0442959a8af43fa76be47ad3374c"
    end
  end

  def install
    bin.install "shprd"
    bin.install "shprd-tui"
  end

  test do
    assert_match "shprd #{version}", shell_output("#{bin}/shprd --version")
  end
end
