// Optional macOS CoreMediaIO System Camera Extension scaffold (Swift)
//
// NOTE: macOS requires a paid Apple Developer ID certificate + `com.apple.developer.system-extension.install`
// entitlement to load a CMIOExtensionProvider system-wide in Zoom / FaceTime / Safari.
// For $0 free distribution, LeCam uses its built-in Syphon IOSurface publisher (OBS Studio).
//
// When you obtain a paid Apple Developer ID in the future, add this file to a macOS Camera Extension
// target (`org.lecam.LeCam.CameraExtension`) inside Xcode.

import CoreMediaIO
import CoreVideo
import Foundation

final class LeCamExtensionDeviceSource: NSObject, CMIOExtensionDeviceSource {
    private(set) var device: CMIOExtensionDevice!
    private var streamSource: LeCamExtensionStreamSource!

    init(localizedName: String) {
        super.init()
        let deviceID = UUID(uuidString: "A1B2C3D4-5E6F-4789-9ABC-DEF012345678")!
        self.device = CMIOExtensionDevice(
            localizedName: localizedName,
            deviceID: deviceID,
            legacyDeviceID: nil,
            source: self
        )
        let dims = CMVideoDimensions(width: 1280, height: 720)
        var fmtDesc: CMFormatDescription?
        CMVideoFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            codecType: kCVPixelFormatType_32BGRA,
            width: dims.width,
            height: dims.height,
            extensions: nil,
            formatDescriptionOut: &fmtDesc
        )
        let streamFormat = CMIOExtensionStreamFormat(
            formatDescription: fmtDesc!,
            maxFrameDuration: CMTime(value: 1, timescale: 30),
            minFrameDuration: CMTime(value: 1, timescale: 60),
            validFrameDurations: nil
        )
        self.streamSource = LeCamExtensionStreamSource(
            localizedName: "LeCam Video",
            streamID: UUID(uuidString: "B2C3D4E5-6F70-489A-ABCD-EF0123456789")!,
            streamFormat: streamFormat,
            device: self.device
        )
        try? self.device.addStream(self.streamSource.stream)
    }

    var availableProperties: Set<CMIOExtensionProperty> {
        [.deviceTransportType, .deviceModel]
    }

    func deviceProperties(forProperties properties: Set<CMIOExtensionProperty>) throws -> CMIOExtensionDeviceProperties {
        let props = CMIOExtensionDeviceProperties(dictionary: [:])
        if properties.contains(.deviceTransportType) {
            props.transportType = kIOAudioDeviceTransportTypeVirtual
        }
        if properties.contains(.deviceModel) {
            props.model = "LeCam Virtual Camera"
        }
        return props
    }

    func setDeviceProperties(_ deviceProperties: CMIOExtensionDeviceProperties) throws {}
}

final class LeCamExtensionStreamSource: NSObject, CMIOExtensionStreamSource {
    private(set) var stream: CMIOExtensionStream!
    let device: CMIOExtensionDevice
    private let streamFormat: CMIOExtensionStreamFormat

    init(localizedName: String, streamID: UUID, streamFormat: CMIOExtensionStreamFormat, device: CMIOExtensionDevice) {
        self.device = device
        self.streamFormat = streamFormat
        super.init()
        self.stream = CMIOExtensionStream(
            localizedName: localizedName,
            streamID: streamID,
            direction: .source,
            clockType: .hostTime,
            source: self
        )
    }

    var formats: [CMIOExtensionStreamFormat] { [streamFormat] }
    var availableProperties: Set<CMIOExtensionProperty> { [.streamActiveFormatIndex, .streamFrameDuration] }

    func streamProperties(forProperties properties: Set<CMIOExtensionProperty>) throws -> CMIOExtensionStreamProperties {
        let props = CMIOExtensionStreamProperties(dictionary: [:])
        if properties.contains(.streamActiveFormatIndex) { props.activeFormatIndex = 0 }
        if properties.contains(.streamFrameDuration) { props.frameDuration = CMTime(value: 1, timescale: 30) }
        return props
    }

    func setStreamProperties(_ streamProperties: CMIOExtensionStreamProperties) throws {}

    func authorizedToStartStream(for client: CMIOExtensionClient) -> Bool { true }
    func startStream() throws {}
    func stopStream() throws {}
}
