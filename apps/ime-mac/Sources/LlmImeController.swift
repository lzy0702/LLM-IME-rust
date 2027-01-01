import AppKit
import Carbon
import CoreGraphics
import Foundation
import InputMethodKit

private let abcKeyboardLayoutID = "com.apple.keylayout.ABC"
private let verticalLayoutDefaultsKey = "candidateVertical"
private let notFoundRange = NSRange(location: NSNotFound, length: 0)

@objc(LlmImeController)
final class LlmImeController: IMKInputController {
    private var currentSessionId: String = ""
    private var hasMarkedText = false
    private weak var lastClient: IMKTextInput?

    private static var candidateVertical: Bool {
        get { UserDefaults.standard.bool(forKey: verticalLayoutDefaultsKey) }
        set { UserDefaults.standard.set(newValue, forKey: verticalLayoutDefaultsKey) }
    }

    private static func sanitizeSessionComponent(_ raw: String) -> String {
        var out = ""
        out.reserveCapacity(min(raw.count, 64))
        for scalar in raw.unicodeScalars {
            if out.count >= 64 {
                break
            }
            let v = scalar.value
            let isAsciiAlnum = (v >= 0x30 && v <= 0x39)
                || (v >= 0x41 && v <= 0x5A)
                || (v >= 0x61 && v <= 0x7A)
            if isAsciiAlnum || v == 0x2E || v == 0x5F || v == 0x2D {
                out.unicodeScalars.append(scalar)
            } else {
                out.append("_")
            }
        }
        return out
    }

    private static func frontmostWindowID(for pid: pid_t) -> CGWindowID? {
        guard let infoList = CGWindowListCopyWindowInfo(
            [.optionOnScreenOnly, .excludeDesktopElements],
            kCGNullWindowID
        ) as? [[String: Any]] else {
            return nil
        }

        var fallbackWindowID: CGWindowID?
        for entry in infoList {
            guard let ownerPid = entry[kCGWindowOwnerPID as String] as? NSNumber,
                  ownerPid.int32Value == pid,
                  let layer = entry[kCGWindowLayer as String] as? NSNumber,
                  layer.intValue == 0,
                  let windowNumber = entry[kCGWindowNumber as String] as? NSNumber else {
                continue
            }
            if let alpha = entry[kCGWindowAlpha as String] as? NSNumber,
               alpha.doubleValue <= 0.01 {
                continue
            }
            let wid = CGWindowID(windowNumber.uint32Value)
            if fallbackWindowID == nil {
                fallbackWindowID = wid
            }
            if let boundsDict = entry[kCGWindowBounds as String] as? NSDictionary,
               let rect = CGRect(dictionaryRepresentation: boundsDict as CFDictionary),
               rect.width >= 32,
               rect.height >= 32 {
                return wid
            }
        }
        return fallbackWindowID
    }

    private func resolveFocusSessionId(client textClient: IMKTextInput?) -> String {
        let clientBundle = textClient?.bundleIdentifier() ?? ""
        let sanitizedClientBundle = Self.sanitizeSessionComponent(clientBundle)
        let frontmost = NSWorkspace.shared.frontmostApplication
        let frontmostBundle = frontmost?.bundleIdentifier ?? ""

        if let app = frontmost, sanitizedClientBundle.isEmpty || clientBundle == frontmostBundle {
            let pid = app.processIdentifier
            if let wid = Self.frontmostWindowID(for: pid) {
                return "mac-\(pid)-w\(wid)"
            }
            if !sanitizedClientBundle.isEmpty {
                return "mac-\(pid)-\(sanitizedClientBundle)"
            }
            return "mac-\(pid)"
        }

        if !sanitizedClientBundle.isEmpty {
            return "mac-app-\(sanitizedClientBundle)"
        }

        return "mac-ctrl-\(UInt(bitPattern: ObjectIdentifier(self)))"
    }

    override init!(server: IMKServer!, delegate: Any!, client inputClient: Any!) {
        super.init(server: server, delegate: delegate, client: inputClient)
        if let textClient = inputClient as? IMKTextInput {
            lastClient = textClient
            textClient.overrideKeyboard(withKeyboardNamed: abcKeyboardLayoutID)
        }
        currentSessionId = resolveFocusSessionId(client: lastClient)
        syncLayoutPreferenceToRustIfNeeded()
    }

    private func syncLayoutPreferenceToRustIfNeeded() {
        let wantVertical = Self.candidateVertical
        if let state = RustBridge.shared.getState(), state.vertical_layout != wantVertical {
            RustBridge.shared.toggleLayout()
        }
    }

    private func resolveClient(_ sender: Any!) -> IMKTextInput? {
        if let textClient = sender as? IMKTextInput {
            lastClient = textClient
            return textClient
        }
        if let textClient = client() {
            lastClient = textClient
            return textClient
        }
        return lastClient
    }

    override func activateServer(_ sender: Any!) {
        super.activateServer(sender)
        let textClient = resolveClient(sender)
        textClient?.overrideKeyboard(withKeyboardNamed: abcKeyboardLayoutID)
        syncLayoutPreferenceToRustIfNeeded()
        currentSessionId = resolveFocusSessionId(client: textClient)
        RustBridge.shared.ensureActive(controller: self, sessionId: currentSessionId)
    }

    override func deactivateServer(_ sender: Any!) {
        let textClient = resolveClient(sender)
        if hasMarkedText {
            if let flushed = RustBridge.shared.flushComposition(), !flushed.isEmpty {
                textClient?.insertText(flushed, replacementRange: notFoundRange)
            } else {
                textClient?.setMarkedText(
                    "",
                    selectionRange: NSRange(location: 0, length: 0),
                    replacementRange: notFoundRange
                )
            }
            hasMarkedText = false
        }
        RustBridge.shared.deactivateIfCurrent(controller: self, sessionId: currentSessionId)
        super.deactivateServer(sender)
    }

    override func commitComposition(_ sender: Any!) {
        let textClient = resolveClient(sender)
        if hasMarkedText {
            if let flushed = RustBridge.shared.flushComposition(), !flushed.isEmpty {
                textClient?.insertText(flushed, replacementRange: notFoundRange)
            } else {
                textClient?.setMarkedText(
                    "",
                    selectionRange: NSRange(location: 0, length: 0),
                    replacementRange: notFoundRange
                )
            }
            hasMarkedText = false
        }
        if RustBridge.shared.activeController === self {
            CandidatePanel.shared.hide()
        }
    }

    override func recognizedEvents(_ sender: Any!) -> Int {
        Int(NSEvent.EventTypeMask([.keyDown, .flagsChanged]).rawValue)
    }

    override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        guard let event = event else {
            return false
        }
        let textClient = resolveClient(sender)
        if RustBridge.shared.activeController !== self || currentSessionId.isEmpty {
            currentSessionId = resolveFocusSessionId(client: textClient)
        }
        RustBridge.shared.ensureActive(controller: self, sessionId: currentSessionId)

        let isFlagsChanged = event.type == .flagsChanged
        let chars = isFlagsChanged ? nil : event.characters
        let mask = RustBridge.shared.handleKey(
            keyCode: event.keyCode,
            modifierFlags: UInt64(event.modifierFlags.rawValue),
            mouseButtons: UInt64(NSEvent.pressedMouseButtons),
            chars: chars,
            isFlagsChanged: isFlagsChanged
        )

        applyActionMask(mask, client: textClient)

        if isFlagsChanged {
            return false
        }
        return mask.contains(.handled)
    }

    func applyActionMask(_ mask: ImeActionMask, client textClient: IMKTextInput? = nil) {
        let activeClient = textClient ?? lastClient ?? client()
        var state = RustBridge.shared.getState()

        // 1. COMMIT must run BEFORE UPDATE_PREEDIT.
        if mask.contains(.commit) {
            if let commitText = RustBridge.shared.takeCommitText(), !commitText.isEmpty {
                activeClient?.insertText(commitText, replacementRange: notFoundRange)
                hasMarkedText = false
            }
            state = RustBridge.shared.getState()
        }

        // 2. UPDATE_PREEDIT is an independent `if` (never `else if`).
        if mask.contains(.updatePreedit) {
            let preedit = state?.preedit ?? ""
            if !preedit.isEmpty {
                let endLocation = preedit.utf16.count
                var attrs: [NSAttributedString.Key: Any] = [
                    .underlineStyle: NSUnderlineStyle.single.rawValue,
                ]
                if let markAttrs = mark(forStyle: Int(kTSMHiliteSelectedRawText), at: NSRange(location: 0, length: endLocation)) {
                    for (key, value) in markAttrs {
                        if let attrKey = key as? NSAttributedString.Key {
                            attrs[attrKey] = value
                        } else if let strKey = key as? String {
                            attrs[NSAttributedString.Key(rawValue: strKey)] = value
                        }
                    }
                }
                let marked = NSAttributedString(string: preedit, attributes: attrs)
                activeClient?.setMarkedText(
                    marked,
                    selectionRange: NSRange(location: endLocation, length: 0),
                    replacementRange: notFoundRange
                )
                hasMarkedText = true
            } else if hasMarkedText {
                // Only clear marked text when we actually have an active marked range.
                activeClient?.setMarkedText(
                    "",
                    selectionRange: NSRange(location: 0, length: 0),
                    replacementRange: notFoundRange
                )
                hasMarkedText = false
            }
        }

        // 3. Update candidate panel AFTER setMarkedText so caret query sees the new marked range.
        if mask.contains(.updateCandidates) || mask.contains(.updatePreedit) || mask.contains(.commit) || mask.contains(.modeChanged) {
            if let state = state {
                updateCandidatePanel(state: state, client: activeClient)
            } else {
                CandidatePanel.shared.hide()
            }
        }
    }

    func refreshCandidatesFromBridge() {
        guard RustBridge.shared.activeController === self else {
            return
        }
        guard let state = RustBridge.shared.getState() else {
            CandidatePanel.shared.hide()
            return
        }
        updateCandidatePanel(state: state, client: lastClient ?? client())
    }

    private func updateCandidatePanel(state: ImeState, client textClient: IMKTextInput?) {
        let shouldShow = state.composing || !state.candidates.isEmpty
        if !shouldShow {
            CandidatePanel.shared.hide()
            return
        }
        CandidatePanel.shared.update(
            state: state,
            vertical: Self.candidateVertical,
            client: textClient,
            sessionId: currentSessionId
        )
    }

    // MARK: - Flat Menu (autoenablesItems = false, all actions take Any?)

    override func menu() -> NSMenu! {
        let menu = NSMenu(title: "LLM-IME")
        menu.autoenablesItems = false

        let state = RustBridge.shared.getState()
        let isAscii = state?.ascii_mode ?? false
        let punctStyle = state?.punct_style ?? 0
        let charset = state?.charset ?? 0
        let isVertical = Self.candidateVertical

        let statusTitle: String
        if let rawStatus = state?.status_text, !rawStatus.isEmpty {
            statusTitle = "状态：\(rawStatus)"
        } else if state?.connected == true {
            statusTitle = "状态：后台引擎已连接"
        } else {
            statusTitle = "状态：后台引擎未连接"
        }
        let statusItem = NSMenuItem(title: statusTitle, action: nil, keyEquivalent: "")
        statusItem.isEnabled = false
        menu.addItem(statusItem)
        menu.addItem(.separator())

        func addItem(_ title: String, action: Selector, checked: Bool = false) {
            let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
            item.target = self
            item.state = checked ? .on : .off
            menu.addItem(item)
        }

        addItem(isAscii ? "切换到中文" : "切换到英文", action: #selector(toggleChineseEnglish(_:)))
        addItem("全角标点", action: #selector(selectPunctFull(_:)), checked: punctStyle == 0)
        addItem("半角标点", action: #selector(selectPunctHalf(_:)), checked: punctStyle == 1)
        addItem("智能标点", action: #selector(selectPunctAuto(_:)), checked: punctStyle == 2)
        menu.addItem(.separator())

        addItem("简繁转换：原样", action: #selector(selectCharsetOff(_:)), checked: charset == 0)
        addItem("简繁转换：简体", action: #selector(selectCharsetSimplified(_:)), checked: charset == 1)
        addItem("简繁转换：繁体", action: #selector(selectCharsetTraditional(_:)), checked: charset == 2)
        menu.addItem(.separator())

        addItem(isVertical ? "候选框：切换为横排" : "候选框：切换为竖排", action: #selector(toggleCandidateLayout(_:)))
        menu.addItem(.separator())

        addItem("清空当前窗口上下文", action: #selector(resetCurrentSessionContext(_:)))
        menu.addItem(.separator())

        addItem("打开管理设置页", action: #selector(openAdminOrModels(_:)))
        addItem("打开模型目录", action: #selector(openModelsDirectory(_:)))
        addItem("重启后台引擎", action: #selector(restartBackendEngine(_:)))

        return menu
    }

    @objc func toggleChineseEnglish(_ sender: Any?) {
        let mask = RustBridge.shared.toggleMode()
        applyActionMask(mask, client: lastClient ?? client())
    }

    @objc func selectPunctFull(_ sender: Any?) {
        RustBridge.shared.setPunctStyle(0)
        refreshCandidatesFromBridge()
    }

    @objc func selectPunctHalf(_ sender: Any?) {
        RustBridge.shared.setPunctStyle(1)
        refreshCandidatesFromBridge()
    }

    @objc func selectPunctAuto(_ sender: Any?) {
        RustBridge.shared.setPunctStyle(2)
        refreshCandidatesFromBridge()
    }

    @objc func selectCharsetOff(_ sender: Any?) {
        RustBridge.shared.setCharset(0)
        refreshCandidatesFromBridge()
    }

    @objc func selectCharsetSimplified(_ sender: Any?) {
        RustBridge.shared.setCharset(1)
        refreshCandidatesFromBridge()
    }

    @objc func selectCharsetTraditional(_ sender: Any?) {
        RustBridge.shared.setCharset(2)
        refreshCandidatesFromBridge()
    }

    @objc func toggleCandidateLayout(_ sender: Any?) {
        Self.candidateVertical.toggle()
        RustBridge.shared.toggleLayout()
        refreshCandidatesFromBridge()
    }

    @objc func resetCurrentSessionContext(_ sender: Any?) {
        let activeClient = lastClient ?? client()
        if hasMarkedText {
            activeClient?.setMarkedText(
                "",
                selectionRange: NSRange(location: 0, length: 0),
                replacementRange: notFoundRange
            )
            hasMarkedText = false
        }
        if currentSessionId.isEmpty {
            currentSessionId = resolveFocusSessionId(client: activeClient)
        }
        RustBridge.shared.ensureActive(controller: self, sessionId: currentSessionId)
        RustBridge.shared.resetSession()
        CandidatePanel.shared.hide()
    }

    @objc func openAdminOrModels(_ sender: Any?) {
        if let state = RustBridge.shared.getState(), state.missing_model {
            openModelsDirectory(sender)
            return
        }
        if let urlString = RustBridge.shared.getAdminURL(),
           let url = URL(string: urlString) {
            NSWorkspace.shared.open(url)
        } else {
            openModelsDirectory(sender)
        }
    }

    @objc func openModelsDirectory(_ sender: Any?) {
        guard let dir = RustBridge.shared.getModelsDir(), !dir.isEmpty else {
            return
        }
        let url = URL(fileURLWithPath: dir, isDirectory: true)
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        NSWorkspace.shared.open(url)
    }

    @objc func restartBackendEngine(_ sender: Any?) {
        RustBridge.shared.restartBackend()
    }
}
