# Optional macOS CoreMediaIO System Camera Extension

By default, LeCam on macOS ships with a **zero-entitlement Syphon IOSurface publisher** built directly into `lecam`, which feeds **OBS Studio** (and Resolume / VDMX / MadMapper) at 60 fps with `$0` Apple Developer fees.

If you later obtain a paid Apple Developer Program membership (`$99/yr`) and want a system-wide virtual webcam visible in Safari, FaceTime, Zoom, and Google Meet:

1. Create a **Camera Extension** target in Xcode (`org.lecam.LeCam.CameraExtension`) embedded inside `LeCam.app/Contents/Library/SystemExtensions/`.
2. Add `LeCamCameraExtensionProvider.swift` to the extension target and enable the `com.apple.developer.system-extension.install` entitlement.
3. Sign with your Developer ID Application certificate and notarize via `xcrun notarytool`.
