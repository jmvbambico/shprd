# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.17"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.17/shprd-0.1.17-aarch64-apple-darwin.tar.gz"
      sha256 "71dc40518069aa8fcfacfc69772b38616554fbd579828aa19493a7984e5a2522"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.17/shprd-0.1.17-x86_64-apple-darwin.tar.gz"
      sha256 "9645a47dbf587edc480b101761c69b9761f9872bb22969a88c5f805dc6b73f5c"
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
