# Building & Shipping LeCam as a Flatpak (Flathub)

LeCam targets `org.freedesktop.Platform//25.08`, which already ships GStreamer (`opusenc`, `good`, `bad` VA-API, `pipewire`), `libpipewire`, Wayland, X11, and Vulkan ICD loaders. Pure-Rust `nnnoiseless` (RNNoise) and `libjpeg-turbo 3.x` are statically embedded in the binary.

## Local Build & Install

1. Install the Freedesktop 25.08 SDK and Rust/LLVM extensions:
   ```bash
   flatpak install -y flathub \
     org.freedesktop.Platform//25.08 \
     org.freedesktop.Sdk//25.08 \
     org.freedesktop.Sdk.Extension.rust-stable//25.08 \
     org.freedesktop.Sdk.Extension.llvm21//25.08
   ```

2. Generate offline Cargo sources from `Cargo.lock` using `flatpak-cargo-generator.py`:
   ```bash
   python3 flatpak-cargo-generator.py Cargo.lock -o packaging/flatpak/cargo-sources.json
   ```

3. Build and install locally (or export a single-file `.flatpak` bundle):
   ```bash
   flatpak-builder --user --install --force-clean build-flatpak packaging/flatpak/org.lecam.LeCam.yml
   flatpak run org.lecam.LeCam
   ```

4. Build a redistributable `.flatpak` bundle:
   ```bash
   flatpak-builder --force-clean --repo=flatpak-repo build-flatpak packaging/flatpak/org.lecam.LeCam.yml
   flatpak build-bundle flatpak-repo lecam-x86_64.flatpak org.lecam.LeCam
   ```

## Flathub Submission Checklist

- Replace `type: dir` with the tagged GitHub archive tarball + `sha256` in `org.lecam.LeCam.yml`.
- Add 1–3 high-resolution PNG screenshots under `<screenshots>` in `assets/org.lecam.LeCam.metainfo.xml`.
- Validate with `flatpak run --command=flatpak-builder-lint org.flatpak.Builder manifest packaging/flatpak/org.lecam.LeCam.yml`.
