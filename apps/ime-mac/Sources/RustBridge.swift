import CoreGraphics
import Foundation

struct ImeActionMask: OptionSet {
    let rawValue: UInt8

    static let none = ImeActionMask([])
    static let handled = ImeActionMask(rawValue: LLM_IME_ACT_HANDLED)
    static let commit = ImeActionMask(rawValue: LLM_IME_ACT_COMMIT)
    static let updatePreedit = ImeActionMask(rawValue: LLM_IME_ACT_UPDATE_PREEDIT)
    static let updateCandidates = ImeActionMask(rawValue: LLM_IME_ACT_UPDATE_CANDIDATES)
    static let modeChanged = ImeActionMask(rawValue: LLM_IME_ACT_MODE_CHANGED)
}

struct ImeCandidate: Decodable {
    let word: String
    let consumed_keys: Int
    let local: Bool
    let informational: Bool
}

struct ImeState: Decodable {
    let preedit: String
    let composing: Bool
    let loading: Bool
    let offline: Bool
    let connected: Bool
    let ascii_mode: Bool
    let punct_style: UInt8
    let charset: UInt8
    let vertical_layout: Bool
    let special_mode: UInt8
    let page_size: Int
    let page_start: Int
    let page_count: Int
    let selected_index: Int
    let total_candidates: Int
    let candidates: [ImeCandidate]
    let launcher_state: String
    let status_text: String
    let missing_model: Bool
    let session_id: String
}

struct ImeRect: Decodable {
    let left: Float
    let top: Float
    let right: Float
    let bottom: Float

    var cgRect: CGRect {
        CGRect(
            x: CGFloat(left),
            y: CGFloat(top),
            width: CGFloat(max(0, right - left)),
            height: CGFloat(max(0, bottom - top))
        )
    }
}

struct ImeLayoutItem: Decodable {
    let candidate_index: Int
    let bounds: ImeRect
}

struct ImeLayout: Decodable {
    let width: Float
    let height: Float
    let footer_height: Float
    let previous_page_button: ImeRect
    let next_page_button: ImeRect
    let page_indicator: ImeRect
    let items: [ImeLayoutItem]
}

enum ImeHitTestResult {
    case candidate(Int)
    case prevPage
    case nextPage
    case miss

    init(rawValue: Int32) {
        if rawValue >= 0 {
            self = .candidate(Int(rawValue))
        } else if rawValue == -1 {
            self = .prevPage
        } else if rawValue == -2 {
            self = .nextPage
        } else {
            self = .miss
        }
    }
}

private let rustStateChangedCallback: @convention(c) (UnsafeMutableRawPointer?) -> Void = { _ in
    DispatchQueue.main.async {
        RustBridge.shared.handleAsyncStateChanged()
    }
}

final class RustBridge {
    static let shared = RustBridge()

    private var handle: OpaquePointer?
    private let decoder = JSONDecoder()

    weak var activeController: LlmImeController?
    private(set) var activeSessionId: String?

    private init() {
        let callbacks = LlmImeCallbacks(
            user_data: nil,
            on_state_changed: rustStateChangedCallback
        )
        handle = llm_ime_create(callbacks)
    }

    deinit {
        if let h = handle {
            llm_ime_destroy(h)
            handle = nil
        }
    }

    private func takeOwnedString(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
        guard let ptr = ptr else {
            return nil
        }
        defer {
            llm_ime_string_free(ptr)
        }
        return String(cString: ptr)
    }

    func handleAsyncStateChanged() {
        guard let controller = activeController else {
            return
        }
        controller.refreshCandidatesFromBridge()
    }

    func ensureActive(controller: LlmImeController, sessionId: String) {
        guard let h = handle else {
            return
        }
        let needsActivate = (activeController !== controller) || (activeSessionId != sessionId)
        activeController = controller
        activeSessionId = sessionId
        guard needsActivate else {
            return
        }
        let flags = CGEventSource.flagsState(.combinedSessionState).rawValue
        sessionId.withCString { cSessionId in
            llm_ime_activate_session(h, cSessionId, flags)
        }
    }

    func deactivateIfCurrent(controller: LlmImeController, sessionId: String) {
        guard activeController === controller else {
            return
        }
        if let h = handle {
            sessionId.withCString { cSessionId in
                llm_ime_deactivate_session(h, cSessionId)
            }
        }
        activeController = nil
        activeSessionId = nil
        CandidatePanel.shared.hide()
    }

    func resetSession() {
        guard let h = handle else {
            return
        }
        llm_ime_reset_session(h)
    }

    func handleKey(
        keyCode: UInt16,
        modifierFlags: UInt64,
        mouseButtons: UInt64,
        chars: String?,
        isFlagsChanged: Bool
    ) -> ImeActionMask {
        guard let h = handle else {
            return .none
        }
        let raw: UInt8
        if let chars = chars {
            raw = chars.withCString { cChars in
                llm_ime_handle_key(h, keyCode, modifierFlags, mouseButtons, cChars, isFlagsChanged)
            }
        } else {
            raw = llm_ime_handle_key(h, keyCode, modifierFlags, mouseButtons, nil, isFlagsChanged)
        }
        return ImeActionMask(rawValue: raw)
    }

    func takeCommitText() -> String? {
        guard let h = handle else {
            return nil
        }
        return takeOwnedString(llm_ime_take_commit_text(h))
    }

    func flushComposition() -> String? {
        guard let h = handle else {
            return nil
        }
        return takeOwnedString(llm_ime_flush_composition(h))
    }

    func commitCandidate(pageItemIndex: Int) -> ImeActionMask {
        guard let h = handle, pageItemIndex >= 0 else {
            return .none
        }
        let raw = llm_ime_commit_candidate(h, UInt(pageItemIndex))
        return ImeActionMask(rawValue: raw)
    }

    func turnPage(delta: Int32) -> ImeActionMask {
        guard let h = handle else {
            return .none
        }
        let raw = llm_ime_turn_page(h, delta)
        return ImeActionMask(rawValue: raw)
    }

    func getState() -> ImeState? {
        guard let h = handle,
              let json = takeOwnedString(llm_ime_get_state_json(h)),
              let data = json.data(using: .utf8) else {
            return nil
        }
        return try? decoder.decode(ImeState.self, from: data)
    }

    func computeLayout(
        vertical: Bool,
        statusWidth: Float,
        pageIndicatorWidth: Float,
        itemTextWidths: [Float],
        maxWidth: Float
    ) -> ImeLayout? {
        guard let h = handle else {
            return nil
        }
        let jsonPtr: UnsafeMutablePointer<CChar>? = itemTextWidths.withUnsafeBufferPointer { buffer in
            llm_ime_compute_layout_json(
                h,
                vertical,
                statusWidth,
                pageIndicatorWidth,
                buffer.baseAddress,
                UInt(buffer.count),
                maxWidth
            )
        }
        guard let json = takeOwnedString(jsonPtr),
              let data = json.data(using: .utf8) else {
            return nil
        }
        return try? decoder.decode(ImeLayout.self, from: data)
    }

    func hitTest(x: Float, y: Float) -> ImeHitTestResult {
        guard let h = handle else {
            return .miss
        }
        return ImeHitTestResult(rawValue: llm_ime_hit_test(h, x, y))
    }

    func toggleMode() -> ImeActionMask {
        guard let h = handle else {
            return .none
        }
        return ImeActionMask(rawValue: llm_ime_toggle_mode(h))
    }

    func togglePunct() -> ImeActionMask {
        guard let h = handle else {
            return .none
        }
        return ImeActionMask(rawValue: llm_ime_toggle_punct(h))
    }

    func setPunctStyle(_ style: UInt8) {
        guard let h = handle else {
            return
        }
        llm_ime_set_punct_style(h, style)
    }

    func setCharset(_ mode: UInt8) {
        guard let h = handle else {
            return
        }
        llm_ime_set_charset(h, mode)
    }

    func toggleLayout() {
        guard let h = handle else {
            return
        }
        llm_ime_toggle_layout(h)
    }

    func getAdminURL() -> String? {
        guard let h = handle else {
            return nil
        }
        return takeOwnedString(llm_ime_get_admin_url(h))
    }

    func getModelsDir() -> String? {
        guard let h = handle else {
            return nil
        }
        return takeOwnedString(llm_ime_get_models_dir(h))
    }

    func restartBackend() {
        guard let h = handle else {
            return
        }
        llm_ime_restart_backend(h)
    }
}
