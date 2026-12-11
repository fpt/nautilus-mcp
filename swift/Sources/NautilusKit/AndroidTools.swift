import CoreGraphics
import Foundation
import NautilusBridge

/// One Android primitive, forwarded to the Rust core.
///
/// The Rust side owns the tool list and their schemas, so adding an Android
/// primitive there makes it appear here with no Swift change at all — this
/// class is the whole binding.
///
/// The one thing it adds is frame capture: any Android tool that returns an
/// image gets that image registered in the [`FrameStore`] and its id appended
/// to the text. That is what lets `android_observe` be followed by `image_ocr`
/// without sending the screenshot back across the protocol.
@MainActor
public final class AndroidTool: MCPTool {
    private let controller: AndroidController
    private let spec: ToolSpec
    private let schema: JSONValue
    private let store: FrameStore?

    public var name: String { spec.name }
    public var description: String { spec.description }
    public var inputSchema: JSONValue { schema }

    init(controller: AndroidController, spec: ToolSpec, store: FrameStore?) {
        self.controller = controller
        self.spec = spec
        self.store = store
        // Rust renders the schema as JSON. If it ever fails to parse, advertise
        // an empty object rather than dropping the tool: a tool that takes no
        // arguments is still usable, a missing one is not.
        self.schema = (try? JSONValue.parse(spec.inputSchema)) ?? .objectSchema(properties: [:])
    }

    /// Android tools that only look. Everything else is assumed to change the
    /// world, so a primitive added to the Rust side later is stale-safe without
    /// anyone remembering to list it here.
    ///
    /// `android_wait` is deliberately NOT in this set: animations play and
    /// creatures walk while nothing is being pressed, so a frame from before a
    /// wait is just as out of date as one from before a tap.
    private static let observational: Set<String> = ["android_observe", "android_info"]

    public func call(_ arguments: [String: JSONValue]) async throws -> MCPToolResult {
        let argsJson = try JSONValue.object(arguments).serialized()
        let output = try controller.call(name: spec.name, argsJson: argsJson)

        if !Self.observational.contains(spec.name) {
            store?.worldChanged()
        }

        var text = output.text
        let images = output.images.map { MCPImage(base64: $0.base64, mimeType: $0.mediaType) }

        if let store, let first = output.images.first,
            let decoded = ImageCoding.decode(base64: first.base64)
        {
            // Which device answered, so a later tap or diff can be held to it.
            let device = controller.targetSerial(name: spec.name, argsJson: argsJson)
            let frame = store.register(image: decoded, source: "android", device: device)
            text += " frame_id=\(frame.id) — crop, OCR or diff it without re-capturing."
        }
        return MCPToolResult(text: text, images: images)
    }
}

/// Tap the centre of a region found by `image_regions`.
///
/// Thin sugar over `android_tap`, not a new capability: it converts the
/// region's centre to normalized coordinates and calls the same primitive. It
/// exists because transcribing four floats from a region listing into a tap is
/// exactly the step where a digit gets dropped.
@MainActor
public final class AndroidTapRegionTool: MCPTool {
    private let controller: AndroidController
    private let store: FrameStore

    public init(controller: AndroidController, store: FrameStore) {
        self.controller = controller
        self.store = store
    }

    public var name: String { "android_tap_region" }
    public var description: String {
        "Tap the centre of a region on the Android screen, naming it by the id image_regions gave "
            + "it, or by an explicit box. Equivalent to computing the centre yourself and calling "
            + "android_tap. Like any tap it claims nothing: observe again to see what happened."
    }
    public var inputSchema: JSONValue {
        .objectSchema(properties: [
            "frame_id": FrameArgs.frameIdProperty,
            "region_id": .property("string", "A region id from image_regions on that frame."),
            "region": NormRect.schema,
            "device": .property(
                "string",
                "Which Android device, as for android_tap. Defaults to the device the frame was "
                    + "captured from; naming a different one is refused."),
        ])
    }

    public func call(_ arguments: [String: JSONValue]) async throws -> MCPToolResult {
        let (frame, area) = try FrameArgs.resolve(arguments, in: store)
        guard let target = area else {
            throw ToolFailure("android_tap_region needs a `region_id` or `region`")
        }
        // A region on a crop is already stored in root coordinates, and Android
        // input is normalized against that same root frame — so the centre goes
        // straight through with no conversion.
        guard frame.source == "android" else {
            throw ToolFailure(
                "frame \(frame.id) came from \(frame.source), not the Android device")
        }
        let centre = NormRect(
            x1: target.centerX, y1: target.centerY, x2: target.centerX, y2: target.centerY)
        var tapArgs: [String: JSONValue] = ["x": .number(centre.x1), "y": .number(centre.y1)]
        // The region was read off one device's screen, so that is the device to
        // tap. Naming another would put a tap on a phone at coordinates taken
        // from a different picture — and a tap always reports success.
        if let owner = frame.device {
            if let named = arguments["device"], named != .null {
                let probe = try JSONValue.object(["device": named]).serialized()
                if let target = controller.targetSerial(name: "android_tap", argsJson: probe),
                    target != owner
                {
                    throw ToolFailure(
                        "frame \(frame.id) was captured from \(owner), not \(target); a region "
                            + "on one device's screen says nothing about where to tap another. "
                            + "Observe \(target) and use a region from that frame.")
                }
                tapArgs["device"] = named
            } else {
                tapArgs["device"] = .string(owner)
            }
        } else if let device = arguments["device"] {
            tapArgs["device"] = device
        }
        let args = try JSONValue.object(tapArgs).serialized()
        let output = try controller.call(name: "android_tap", argsJson: args)
        store.worldChanged()
        return MCPToolResult(text: output.text)
    }
}

/// Bind an Android device and wrap every primitive it offers.
///
/// Throws when no usable device is attached, so start-up can report the cause
/// once instead of every call failing later.
@MainActor
public func makeAndroidTools(serial: String?, store: FrameStore) throws -> (
    tools: [MCPTool], summary: String
) {
    let controller = try AndroidController(serial: serial)
    var tools: [MCPTool] = controller.tools().map {
        AndroidTool(controller: controller, spec: $0, store: store)
    }
    // tap_region takes its device from the frame, so it never needs one named.
    tools.append(AndroidTapRegionTool(controller: controller, store: store))
    return (tools, controller.summary())
}

/// Whether a Rust tool's schema makes `device` required — true exactly when
/// several devices are bound. The Swift-only tools follow the Rust side's
/// decision rather than re-deriving it, so the two can never disagree.
func requiresDevice(_ schema: JSONValue) -> Bool {
    guard case .array(let required)? = schema["required"] else { return false }
    return required.contains(.string("device"))
}
