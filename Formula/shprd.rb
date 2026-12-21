# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.13"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.13/shprd-0.1.13-aarch64-apple-darwin.tar.gz"
      sha256 "ce1e732452900b740dd43712815fe7bec40bb68199842a0481de68be08e21abf"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.13/shprd-0.1.13-x86_64-apple-darwin.tar.gz"
      sha256 "2e89a17e3cba2011e8dff2c3f4229efb06a22346196950db7408d4a3be6600ab"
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
