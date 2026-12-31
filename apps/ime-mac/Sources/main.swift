import AppKit
import Carbon
import Foundation
import InputMethodKit

private let defaultBundleID = "com.llmime.inputmethod.LlmIme"
private let defaultConnectionName = "com.llmime.inputmethod.LlmIme_Connection"

private func inputSources(bundleID: String, includeAll: Bool) -> [TISInputSource] {
    let filter = [kTISPropertyBundleID as String: bundleID] as CFDictionary
    guard let list = TISCreateInputSourceList(filter, includeAll)?.takeRetainedValue() as? [TISInputSource] else {
        return []
    }
    return list
}

private func isEnableCapable(_ source: TISInputSource) -> Bool {
    guard let ptr = TISGetInputSourceProperty(source, kTISPropertyInputSourceIsEnableCapable) else {
        return false
    }
    let value = Unmanaged<CFBoolean>.fromOpaque(ptr).takeUnretainedValue()
    return CFBooleanGetValue(value)
}

private func pumpRunLoop(seconds: TimeInterval) {
    _ = CFRunLoopRunInMode(.defaultMode, seconds, false)
}

private func registerInputMethod() -> Never {
    let bundleID = Bundle.main.bundleIdentifier ?? defaultBundleID
    let bundleURL = Bundle.main.bundleURL as CFURL

    let registerStatus = TISRegisterInputSource(bundleURL)
    if registerStatus != noErr {
        fputs("TISRegisterInputSource failed: \(registerStatus)\n", stderr)
    }

    // Do not trust kTISPropertyInputSourceIsEnabled; check includeAll = false for true enabled state.
    let wasEnabled = !inputSources(bundleID: bundleID, includeAll: false).isEmpty

    var discovered = inputSources(bundleID: bundleID, includeAll: true)
    var attempts = 0
    while discovered.isEmpty && attempts < 10 {
        pumpRunLoop(seconds: 0.5)
        discovered = inputSources(bundleID: bundleID, includeAll: true)
        attempts += 1
    }

    if wasEnabled {
        for source in discovered where isEnableCapable(source) {
            _ = TISDisableInputSource(source)
        }
        pumpRunLoop(seconds: 1.0)
        discovered = inputSources(bundleID: bundleID, includeAll: true)
    }

    for source in discovered where isEnableCapable(source) {
        _ = TISEnableInputSource(source)
    }
    pumpRunLoop(seconds: 1.0)

    let visible = !inputSources(bundleID: bundleID, includeAll: false).isEmpty
    print(visible ? "TIS_VISIBLE=1" : "TIS_VISIBLE=0")
    fflush(stdout)
    exit(0)
}

private func unregisterInputMethod() -> Never {
    let bundleID = Bundle.main.bundleIdentifier ?? defaultBundleID
    let sources = inputSources(bundleID: bundleID, includeAll: true)
    for source in sources {
        _ = TISDisableInputSource(source)
    }
    pumpRunLoop(seconds: 0.5)
    exit(0)
}

let args = CommandLine.arguments
if args.contains("--register") {
    registerInputMethod()
}
if args.contains("--unregister") {
    unregisterInputMethod()
}

ProcessInfo.processInfo.disableAutomaticTermination("IMKServer")

let bundleID = Bundle.main.bundleIdentifier ?? defaultBundleID
let connectionName = (Bundle.main.object(forInfoDictionaryKey: "InputMethodConnectionName") as? String)
    ?? defaultConnectionName

// Global strong reference keeps IMKServer alive for the entire process lifetime.
var globalImkServer: IMKServer! = IMKServer(name: connectionName, bundleIdentifier: bundleID)
_ = globalImkServer

// Warm up the Rust core bridge before entering the AppKit event loop.
_ = RustBridge.shared

NSApplication.shared.run()
