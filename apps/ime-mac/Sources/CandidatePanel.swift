import AppKit
import CoreGraphics
import Foundation
import InputMethodKit

final class CandidateContentView: NSView {
    override var isFlipped: Bool { true }

    private var state: ImeState?
    private var layout: ImeLayout?
    private var hoveredCandidateIndex: Int?
    private var pageIndicatorText: String = ""
    private var statusText: String = ""

    private let indexFont = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
    private let wordFont = NSFont.systemFont(ofSize: 15, weight: .regular)
    private let footerFont = NSFont.systemFont(ofSize: 11, weight: .regular)

    func configure(state: ImeState, layout: ImeLayout, pageIndicatorText: String, statusText: String) {
        self.state = state
        self.layout = layout
        self.pageIndicatorText = pageIndicatorText
        self.statusText = statusText
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard let state = state, let layout = layout else {
            return
        }

        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        let accentColor = NSColor.controlAccentColor
        let primaryText = isDark ? NSColor.white : NSColor.labelColor
        let secondaryText = NSColor.secondaryLabelColor

        // Subtle inner border around the popover panel
        let borderPath = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 10, yRadius: 10)
        (isDark ? NSColor.white.withAlphaComponent(0.14) : NSColor.black.withAlphaComponent(0.10)).setStroke()
        borderPath.lineWidth = 1
        borderPath.stroke()

        // Draw candidate items
        for item in layout.items {
            let idx = item.candidate_index
            guard idx >= 0 && idx < state.candidates.count else {
                continue
            }
            let candidate = state.candidates[idx]
            let rect = item.bounds.cgRect
            let isSelected = (state.page_start + idx) == state.selected_index
            let isHovered = hoveredCandidateIndex == idx

            if isSelected {
                let bgPath = NSBezierPath(roundedRect: rect.insetBy(dx: 2, dy: 2), xRadius: 6, yRadius: 6)
                accentColor.withAlphaComponent(isDark ? 0.85 : 0.90).setFill()
                bgPath.fill()
            } else if isHovered {
                let bgPath = NSBezierPath(roundedRect: rect.insetBy(dx: 2, dy: 2), xRadius: 6, yRadius: 6)
                (isDark ? NSColor.white.withAlphaComponent(0.10) : NSColor.black.withAlphaComponent(0.06)).setFill()
                bgPath.fill()
            }

            let labelColor: NSColor = isSelected ? .white : primaryText
            let numColor: NSColor = isSelected ? NSColor.white.withAlphaComponent(0.85) : secondaryText

            let indexStr = "\(idx + 1). " as NSString
            let wordStr = candidate.word as NSString
            let indexAttrs: [NSAttributedString.Key: Any] = [
                .font: indexFont,
                .foregroundColor: numColor,
            ]
            let wordAttrs: [NSAttributedString.Key: Any] = [
                .font: wordFont,
                .foregroundColor: candidate.informational ? secondaryText : labelColor,
            ]

            let indexSize = indexStr.size(withAttributes: indexAttrs)
            let wordSize = wordStr.size(withAttributes: wordAttrs)
            let textY = rect.minY + (rect.height - max(indexSize.height, wordSize.height)) * 0.5
            let startX = rect.minX + 8

            indexStr.draw(at: NSPoint(x: startX, y: textY + (wordSize.height - indexSize.height) * 0.5), withAttributes: indexAttrs)
            wordStr.draw(at: NSPoint(x: startX + indexSize.width, y: textY), withAttributes: wordAttrs)
        }

        let footerAttrs: [NSAttributedString.Key: Any] = [
            .font: footerFont,
            .foregroundColor: secondaryText,
        ]

        if layout.items.isEmpty {
            if !statusText.isEmpty {
                let statusNS = statusText as NSString
                let statusSize = statusNS.size(withAttributes: footerAttrs)
                let statusX = max(10, (bounds.width - statusSize.width) * 0.5)
                let statusY = (bounds.height - statusSize.height) * 0.5
                statusNS.draw(at: NSPoint(x: statusX, y: statusY), withAttributes: footerAttrs)
            }
        } else if layout.footer_height > 0 {
            // Draw footer (status + page controls)
            let footerTop = bounds.height - CGFloat(layout.footer_height)
            let sepColor = isDark ? NSColor.white.withAlphaComponent(0.10) : NSColor.black.withAlphaComponent(0.08)
            sepColor.setFill()
            NSRect(x: 8, y: footerTop, width: max(0, bounds.width - 16), height: 0.5).fill()

            if !statusText.isEmpty {
                let statusNS = statusText as NSString
                let statusSize = statusNS.size(withAttributes: footerAttrs)
                let statusY = footerTop + (CGFloat(layout.footer_height) - statusSize.height) * 0.5
                statusNS.draw(at: NSPoint(x: 10, y: statusY), withAttributes: footerAttrs)
            }
        }

        let prevRect = layout.previous_page_button.cgRect
        let nextRect = layout.next_page_button.cgRect
        let pageRect = layout.page_indicator.cgRect

        if prevRect.width > 0 && prevRect.height > 0 {
            let s = "‹" as NSString
            let sz = s.size(withAttributes: footerAttrs)
            s.draw(at: NSPoint(x: prevRect.midX - sz.width * 0.5, y: prevRect.midY - sz.height * 0.5), withAttributes: footerAttrs)
        }
        if !pageIndicatorText.isEmpty && pageRect.width > 0 {
            let s = pageIndicatorText as NSString
            let sz = s.size(withAttributes: footerAttrs)
            s.draw(at: NSPoint(x: pageRect.midX - sz.width * 0.5, y: pageRect.midY - sz.height * 0.5), withAttributes: footerAttrs)
        }
        if nextRect.width > 0 && nextRect.height > 0 {
            let s = "›" as NSString
            let sz = s.size(withAttributes: footerAttrs)
            s.draw(at: NSPoint(x: nextRect.midX - sz.width * 0.5, y: nextRect.midY - sz.height * 0.5), withAttributes: footerAttrs)
        }
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        let hit = RustBridge.shared.hitTest(x: Float(point.x), y: Float(point.y))
        guard let controller = RustBridge.shared.activeController else {
            return
        }
        switch hit {
        case .candidate(let pageItemIndex):
            let mask = RustBridge.shared.commitCandidate(pageItemIndex: pageItemIndex)
            controller.applyActionMask(mask)
        case .prevPage:
            let mask = RustBridge.shared.turnPage(delta: -1)
            controller.applyActionMask(mask)
        case .nextPage:
            let mask = RustBridge.shared.turnPage(delta: 1)
            controller.applyActionMask(mask)
        case .miss:
            break
        }
    }

    override func scrollWheel(with event: NSEvent) {
        guard let controller = RustBridge.shared.activeController else {
            return
        }
        if event.scrollingDeltaY < -2 {
            let mask = RustBridge.shared.turnPage(delta: 1)
            controller.applyActionMask(mask)
        } else if event.scrollingDeltaY > 2 {
            let mask = RustBridge.shared.turnPage(delta: -1)
            controller.applyActionMask(mask)
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for area in trackingAreas {
            removeTrackingArea(area)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .mouseEnteredAndExited, .activeAlways, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
    }

    override func mouseMoved(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        let hit = RustBridge.shared.hitTest(x: Float(point.x), y: Float(point.y))
        let newHover: Int?
        if case .candidate(let idx) = hit {
            newHover = idx
        } else {
            newHover = nil
        }
        if newHover != hoveredCandidateIndex {
            hoveredCandidateIndex = newHover
            needsDisplay = true
        }
    }

    override func mouseExited(with event: NSEvent) {
        if hoveredCandidateIndex != nil {
            hoveredCandidateIndex = nil
            needsDisplay = true
        }
    }
}

final class CandidatePanel {
    static let shared = CandidatePanel()

    private let panel: NSPanel
    private let effectView: NSVisualEffectView
    private let contentView: CandidateContentView

    private var lastCaretSessionId: String?
    private var lastValidCaretRect: NSRect = .zero

    private let indexFont = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
    private let wordFont = NSFont.systemFont(ofSize: 15, weight: .regular)
    private let footerFont = NSFont.systemFont(ofSize: 11, weight: .regular)

    private init() {
        panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 64),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.level = .popUpMenu
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.isFloatingPanel = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.hidesOnDeactivate = false
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true

        effectView = NSVisualEffectView(frame: panel.contentView?.bounds ?? .zero)
        effectView.material = .popover
        effectView.blendingMode = .behindWindow
        effectView.state = .active
        effectView.wantsLayer = true
        effectView.layer?.cornerRadius = 10
        effectView.layer?.masksToBounds = true
        effectView.autoresizingMask = [.width, .height]

        contentView = CandidateContentView(frame: effectView.bounds)
        contentView.autoresizingMask = [.width, .height]
        effectView.addSubview(contentView)

        panel.contentView = effectView
    }

    func hide() {
        lastCaretSessionId = nil
        lastValidCaretRect = .zero
        panel.orderOut(nil)
    }

    func update(state: ImeState, vertical: Bool, client: IMKTextInput?, sessionId: String) {
        let totalPages = state.page_size > 0
            ? max(1, (state.total_candidates + state.page_size - 1) / state.page_size)
            : 1
        let currentPage = state.page_size > 0 ? (state.page_start / state.page_size) + 1 : 1
        let pageIndicatorText = state.total_candidates > 0 ? "\(currentPage)/\(totalPages)" : ""
        let statusText: String
        if !state.status_text.isEmpty {
            statusText = state.status_text
        } else if state.candidates.isEmpty {
            if state.offline || !state.connected {
                statusText = "正在连接后端…"
            } else if state.loading {
                statusText = "正在生成候选…"
            } else {
                statusText = ""
            }
        } else {
            statusText = ""
        }

        let statusWidth = measureText(statusText, font: footerFont)
        let pageWidth = measureText(pageIndicatorText, font: footerFont)
        let itemWidths: [Float] = state.candidates.enumerated().map { idx, cand in
            let indexWidth = measureText("\(idx + 1). ", font: indexFont)
            let wordWidth = measureText(cand.word, font: wordFont)
            return indexWidth + wordWidth + 16
        }

        let maxPanelWidth: Float = 720
        guard let layout = RustBridge.shared.computeLayout(
            vertical: vertical,
            statusWidth: statusWidth,
            pageIndicatorWidth: pageWidth,
            itemTextWidths: itemWidths,
            maxWidth: maxPanelWidth
        ) else {
            hide()
            return
        }

        panel.appearance = NSApp.effectiveAppearance
        let size = NSSize(width: max(120, CGFloat(layout.width)), height: max(36, CGFloat(layout.height)))
        contentView.configure(
            state: state,
            layout: layout,
            pageIndicatorText: pageIndicatorText,
            statusText: statusText
        )

        let caretRect = resolveCaretRect(client: client, sessionId: sessionId)
        let frame = computePanelFrame(panelSize: size, caretRect: caretRect)
        panel.setFrame(frame, display: true)
        panel.orderFrontRegardless()
    }

    private func measureText(_ text: String, font: NSFont) -> Float {
        guard !text.isEmpty else {
            return 0
        }
        let attrs: [NSAttributedString.Key: Any] = [.font: font]
        let size = (text as NSString).size(withAttributes: attrs)
        return Float(ceil(size.width))
    }

    private func resolveCaretRect(client: IMKTextInput?, sessionId: String) -> NSRect {
        // Tier 1: Query character index 0 lineHeightRectangle after setMarkedText.
        if let client = client {
            var lineRect = NSRect.zero
            _ = client.attributes(forCharacterIndex: 0, lineHeightRectangle: &lineRect)
            if lineRect != .zero && lineRect.origin.x.isFinite && lineRect.origin.y.isFinite {
                lastCaretSessionId = sessionId
                lastValidCaretRect = lineRect
                return lineRect
            }
        }

        // Tier 2: Cached valid caret rect for the same session_id.
        if lastCaretSessionId == sessionId && lastValidCaretRect != .zero {
            return lastValidCaretRect
        }

        // Tier 3: Fall back to current mouse location.
        let mouse = NSEvent.mouseLocation
        return NSRect(x: mouse.x, y: mouse.y, width: 1, height: 18)
    }

    private func computePanelFrame(panelSize: NSSize, caretRect: NSRect) -> NSRect {
        let caretPoint = caretRect.origin
        let targetScreen = NSScreen.screens.first(where: { $0.frame.contains(caretPoint) })
            ?? NSScreen.main
            ?? NSScreen.screens.first

        let gap: CGFloat = 4
        var originX = caretRect.minX
        var originY = caretRect.minY - panelSize.height - gap

        if let visible = targetScreen?.visibleFrame {
            // Flip above the caret if placing below would clip off the bottom edge.
            if originY < visible.minY {
                originY = caretRect.maxY + gap
            }
            // Clamp Y and X strictly within visibleFrame.
            if originY + panelSize.height > visible.maxY {
                originY = visible.maxY - panelSize.height
            }
            if originY < visible.minY {
                originY = visible.minY
            }
            if originX + panelSize.width > visible.maxX {
                originX = visible.maxX - panelSize.width
            }
            if originX < visible.minX {
                originX = visible.minX
            }
        }

        return NSRect(origin: NSPoint(x: originX, y: originY), size: panelSize)
    }
}
