cask "lecam" do
  version "0.3.0"
  sha256 "REPLACE_WITH_SHA256_FROM_RELEASE"

  url "https://github.com/Lavn1sh/lecam/releases/download/v#{version}/lecam-v#{version}-macos-arm64.dmg"
  name "LeCam"
  desc "Native GPU-accelerated webcam studio with WGSL shaders, AI background blur, RNNoise DSP, and Syphon OBS output"
  homepage "https://github.com/Lavn1sh/lecam"

  depends_on macos: ">= :ventura"

  app "LeCam.app"
  binary "#{appdir}/LeCam.app/Contents/MacOS/lecam-cli"

  caveats <<~EOS
    LeCam is ad-hoc signed without a paid Apple Developer ID.
    On first launch, if macOS Gatekeeper blocks opening LeCam, run:
      xattr -dr com.apple.quarantine /Applications/LeCam.app
  EOS
end
