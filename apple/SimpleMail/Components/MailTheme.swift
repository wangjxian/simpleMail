#if os(macOS)
import AppKit
#else
import UIKit
#endif
import SimpleMailCore
import SwiftUI

// MARK: - Semantic Design Tokens

enum MailTheme {
    enum Spacing {
        static let xs: CGFloat = 4
        static let sm: CGFloat = 8
        static let md: CGFloat = 12
        static let lg: CGFloat = 16
        static let xl: CGFloat = 20
        static let xxl: CGFloat = 24
    }

    enum Radius {
        static let sm: CGFloat = 6
        static let md: CGFloat = 10
        static let lg: CGFloat = 14
        static let pill: CGFloat = 999
    }

    enum Colors {
        static let accent = dynamic(light: 0x2563EB, dark: 0x5B9BFF)
        static let accentSoft = dynamicAlpha(light: 0x2563EB, lightAlpha: 0.11, dark: 0x5B9BFF, darkAlpha: 0.18)
        static let accentBorder = dynamicAlpha(light: 0x2563EB, lightAlpha: 0.32, dark: 0x5B9BFF, darkAlpha: 0.42)

        static let surfaceCanvas = dynamic(light: 0xFFFFFF, dark: 0x1C1E22)
        static let surfaceSubtle = dynamic(light: 0xF7F9FC, dark: 0x23262C)
        static let surfaceElevated = dynamic(light: 0xFFFFFF, dark: 0x262A31)
        static let surfaceMuted = dynamic(light: 0xF1F5F9, dark: 0x2C3038)
        static let hoverFill = dynamicAlpha(light: 0x0F172A, lightAlpha: 0.055, dark: 0xFFFFFF, darkAlpha: 0.08)
        static let activeFill = dynamicAlpha(light: 0x0F172A, lightAlpha: 0.09, dark: 0xFFFFFF, darkAlpha: 0.13)
        static let hairline = dynamicAlpha(light: 0x0F172A, lightAlpha: 0.085, dark: 0xFFFFFF, darkAlpha: 0.09)
        static let border = dynamicAlpha(light: 0x0F172A, lightAlpha: 0.12, dark: 0xFFFFFF, darkAlpha: 0.14)

        static let success = dynamic(light: 0x059669, dark: 0x34D399)
        static let successSoft = dynamicAlpha(light: 0x059669, lightAlpha: 0.11, dark: 0x34D399, darkAlpha: 0.16)
        static let warning = dynamic(light: 0xD97706, dark: 0xFBBF24)
        static let warningSoft = dynamicAlpha(light: 0xD97706, lightAlpha: 0.12, dark: 0xFBBF24, darkAlpha: 0.16)
        static let danger = dynamic(light: 0xDC2626, dark: 0xF87171)
        static let dangerSoft = dynamicAlpha(light: 0xDC2626, lightAlpha: 0.11, dark: 0xF87171, darkAlpha: 0.18)
        static let star = dynamic(light: 0xEAB308, dark: 0xFACC15)

#if os(macOS)
        private static func dynamic(light: UInt32, dark: UInt32) -> Color {
            Color(nsColor: NSColor(name: nil) { appearance in
                let isDark = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
                return hexColor(isDark ? dark : light, alpha: 1.0)
            })
        }

        private static func dynamicAlpha(light: UInt32, lightAlpha: CGFloat, dark: UInt32, darkAlpha: CGFloat) -> Color {
            Color(nsColor: NSColor(name: nil) { appearance in
                let isDark = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
                return hexColor(isDark ? dark : light, alpha: isDark ? darkAlpha : lightAlpha)
            })
        }

        private static func hexColor(_ hex: UInt32, alpha: CGFloat) -> NSColor {
            NSColor(
                srgbRed: CGFloat((hex >> 16) & 0xFF) / 255,
                green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255,
                alpha: alpha
            )
        }
#else
        private static func dynamic(light: UInt32, dark: UInt32) -> Color {
            dynamicAlpha(light: light, lightAlpha: 1, dark: dark, darkAlpha: 1)
        }

        private static func dynamicAlpha(light: UInt32, lightAlpha: CGFloat, dark: UInt32, darkAlpha: CGFloat) -> Color {
            Color(uiColor: UIColor { traits in
                let isDark = traits.userInterfaceStyle == .dark
                let hex = isDark ? dark : light
                return UIColor(
                    red: CGFloat((hex >> 16) & 0xFF) / 255,
                    green: CGFloat((hex >> 8) & 0xFF) / 255,
                    blue: CGFloat(hex & 0xFF) / 255,
                    alpha: isDark ? darkAlpha : lightAlpha
                )
            })
        }
#endif
    }

    static func animation(_ reducedMotion: Bool, duration: Double = 0.16) -> Animation? {
        reducedMotion ? nil : .easeOut(duration: duration)
    }
}

// MARK: - App Appearance

/// In-app override of the system light/dark setting. Applied through `NSApp.appearance`
/// so every window, the Settings scene, menus and the WebKit mail body follow it at once.
enum AppearanceMode: String, CaseIterable, Identifiable {
    case system, light, dark

    static let storageKey = "appearanceMode"

    var id: String { rawValue }

    var title: String {
        switch self {
        case .system: "跟随系统"
        case .light: "浅色"
        case .dark: "深色"
        }
    }

    var symbol: String {
        switch self {
        case .system: "circle.lefthalf.filled"
        case .light: "sun.max"
        case .dark: "moon"
        }
    }

    static var stored: AppearanceMode {
        AppearanceMode(rawValue: UserDefaults.standard.string(forKey: storageKey) ?? "") ?? .system
    }

    #if os(macOS)
    @MainActor
    func apply() {
        NSApp.appearance = switch self {
        case .system: nil
        case .light: NSAppearance(named: .aqua)
        case .dark: NSAppearance(named: .darkAqua)
        }
    }
    #else
    var colorScheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }
    #endif
}

#if os(macOS)
extension View {
    /// Renders a `Menu` with its custom label exactly as drawn: no system tint, no extra indicator chevron.
    func mailMenuStyle() -> some View {
        menuStyle(.button)
            .buttonStyle(.plain)
            .menuIndicator(.hidden)
            .fixedSize()
    }
}

#endif

// MARK: - Recipient Display

extension FfiAddress {
    var recipientLabel: String {
        let label = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !email.isEmpty else { return label }
        switch label.lowercased() {
        case "", "hide my email", "隐藏邮件地址", "隱藏我的電子郵件": return email
        default: return label
        }
    }
}

// MARK: - Harmonious Sender Avatar

struct SenderAvatar: View {
    let name: String
    let email: String
    var size: CGFloat = 36
    @AppStorage(SenderIconStore.enabledKey) private var brandIcons = true
    @State private var loaded: (host: String, icon: SenderIcon?)?

    private static let palette: [(top: Color, bottom: Color)] = [
        (Color(red: 0.23, green: 0.51, blue: 0.96), Color(red: 0.15, green: 0.39, blue: 0.92)), // Cobalt
        (Color(red: 0.93, green: 0.27, blue: 0.27), Color(red: 0.82, green: 0.16, blue: 0.18)), // Crimson
        (Color(red: 0.06, green: 0.67, blue: 0.49), Color(red: 0.02, green: 0.55, blue: 0.39)), // Emerald
        (Color(red: 0.39, green: 0.40, blue: 0.95), Color(red: 0.31, green: 0.27, blue: 0.89)), // Indigo
        (Color(red: 0.96, green: 0.62, blue: 0.04), Color(red: 0.85, green: 0.47, blue: 0.02)), // Amber
        (Color(red: 0.05, green: 0.65, blue: 0.77), Color(red: 0.03, green: 0.52, blue: 0.66)), // Teal
        (Color(red: 0.58, green: 0.33, blue: 0.95), Color(red: 0.49, green: 0.23, blue: 0.90)), // Violet
        (Color(red: 0.92, green: 0.28, blue: 0.60), Color(red: 0.82, green: 0.17, blue: 0.47)), // Rose
        (Color(red: 0.95, green: 0.45, blue: 0.16), Color(red: 0.85, green: 0.33, blue: 0.07)), // Terracotta
        (Color(red: 0.39, green: 0.46, blue: 0.55), Color(red: 0.28, green: 0.34, blue: 0.42)), // Slate
    ]

    private var gradientColors: (top: Color, bottom: Color) {
        let key = (email.isEmpty ? name : email).lowercased()
        var hash: UInt64 = 14695981039346656037
        for byte in key.utf8 {
            hash ^= UInt64(byte)
            hash &*= 1099511628211
        }
        return Self.palette[Int(hash % UInt64(Self.palette.count))]
    }

    private var initials: String {
        let source = name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? email.trimmingCharacters(in: .whitespacesAndNewlines)
            : name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let first = source.first else { return "?" }
        // For CJK characters, a single character looks crispest.
        if first.unicodeScalars.first.map({ $0.value >= 0x2E80 }) == true {
            return String(first)
        }
        let words = source
            .split(whereSeparator: { !$0.isLetter && !$0.isNumber })
            .filter { !$0.isEmpty }
        if words.count >= 2, let a = words[0].first, let b = words[1].first {
            return "\(a)\(b)".uppercased()
        }
        return String(first).uppercased()
    }

    var body: some View {
        let host = brandIcons ? SenderIconStore.host(for: email) : nil
        let icon = host.flatMap { host in
            loaded?.host == host ? loaded?.icon : SenderIconStore.shared.cachedIcon(for: host) ?? nil
        }
        ZStack {
            if let icon {
                brand(icon)
            } else {
                monogram
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
        .task(id: host) {
            guard let host else { return }
            let icon = await SenderIconStore.shared.icon(for: host)
            guard !Task.isCancelled else { return }
            loaded = (host, icon)
        }
    }

    private var monogram: some View {
        let colors = gradientColors
        return ZStack {
            Circle()
                .fill(LinearGradient(colors: [colors.top, colors.bottom], startPoint: .topLeading, endPoint: .bottomTrailing))
            Circle()
                .strokeBorder(.white.opacity(0.16), lineWidth: 0.5)
            Text(initials)
                .font(.system(size: size * (initials.count > 1 ? 0.36 : 0.43), weight: .semibold, design: .rounded))
                .foregroundStyle(.white)
                .minimumScaleFactor(0.75)
        }
    }

    private func brand(_ icon: SenderIcon) -> some View {
        let image = Image(decorative: icon.image, scale: 1).resizable().interpolation(.high)
        return ZStack {
            Circle().fill(icon.darkPlate ? Color(red: 0.12, green: 0.14, blue: 0.17) : .white)
            if icon.fillsAvatar {
                image.scaledToFill().frame(width: size, height: size).clipShape(Circle())
            } else {
                image.scaledToFit().frame(width: size * 0.62, height: size * 0.62)
            }
            Circle().strokeBorder(MailTheme.Colors.border, lineWidth: 0.5)
        }
    }
}

// MARK: - Smart Relative Dates

struct MessageDateSection {
    let key: Int
    let messages: [FfiMessageSummary]
}

typealias ArchivePrompt = (accountID: String, accountLabel: String, messageIDs: [Int64])

enum MailDateFormatter {
    static let sectionTitles = ["今天", "昨天", "本周", "本月", "更早"]

    static func sections(_ messages: [FfiMessageSummary]) -> [MessageDateSection] {
        guard !messages.isEmpty else { return [] }
        let calendar = Calendar.current
        let now = Date.now
        let today = calendar.startOfDay(for: now)
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: today) ?? today
        let yesterday = calendar.date(byAdding: .day, value: -1, to: today) ?? today
        let week = calendar.dateInterval(of: .weekOfYear, for: now)
        let month = calendar.dateInterval(of: .month, for: now)
        let groups = Dictionary(grouping: messages) { summary -> Int in
            let date = Date(timeIntervalSince1970: Double(summary.listSortAt))
            if date >= today && date < tomorrow { return 0 }
            if date >= yesterday && date < today { return 1 }
            if let week, date >= week.start && date < week.end { return 2 }
            if let month, date >= month.start && date < month.end { return 3 }
            return 4
        }
        return groups.keys.sorted().map { MessageDateSection(key: $0, messages: groups[$0] ?? []) }
    }

    static func snoozePresets(after now: Date, calendar: Calendar) -> [(title: String, date: Date)] {
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: calendar.startOfDay(for: now))
        let dates = [
            ("今天晚些时候 (+3h)", Optional(now.addingTimeInterval(3 * 3600))),
            ("明天上午 (09:00)", tomorrow.flatMap { calendar.date(bySettingHour: 9, minute: 0, second: 0, of: $0) }),
            ("本周末 (周六 09:00)", calendar.nextDate(after: now, matching: DateComponents(hour: 9, minute: 0, second: 0, weekday: 7), matchingPolicy: .nextTime)),
            ("下周一 (09:00)", tomorrow.flatMap { calendar.nextDate(after: $0, matching: DateComponents(hour: 9, minute: 0, second: 0, weekday: 2), matchingPolicy: .nextTime) }),
        ]
        return dates.compactMap { label, date in date.map { (label, $0) } }
    }

    static func listTimestamp(for epochSeconds: Int64, now: Date = .now) -> String {
        let date = Date(timeIntervalSince1970: Double(epochSeconds))
        let calendar = Calendar.current
        if calendar.isDate(date, inSameDayAs: now) {
            let time = calendar.dateComponents([.hour, .minute], from: date)
            return String(format: "%02d:%02d", time.hour ?? 0, time.minute ?? 0)
        }
        if let yesterday = calendar.date(byAdding: .day, value: -1, to: now),
           calendar.isDate(date, inSameDayAs: yesterday) {
            return "昨天"
        }
        if let weekAgo = calendar.date(byAdding: .day, value: -6, to: calendar.startOfDay(for: now)),
           date >= weekAgo && date < now {
            return date.formatted(.dateTime.weekday(.abbreviated).locale(Locale(identifier: "zh-Hans")))
        }
        if calendar.component(.year, from: date) == calendar.component(.year, from: now) {
            return date.formatted(.dateTime.month(.defaultDigits).day(.defaultDigits).locale(Locale(identifier: "zh-Hans")))
        }
        return date.formatted(.dateTime.year().month(.twoDigits).day(.twoDigits).locale(Locale(identifier: "zh-Hans")))
    }

    static func detailTimestamp(for epochSeconds: Int64) -> String {
        Date(timeIntervalSince1970: Double(epochSeconds))
            .formatted(.dateTime.year().month().day().hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).locale(Locale(identifier: "zh-Hans")))
    }

    static func wakeTimestamp(for epochSeconds: Int64, now: Date = .now) -> String {
        let date = Date(timeIntervalSince1970: Double(epochSeconds))
        let calendar = Calendar.current
        let locale = Locale(identifier: "zh-Hans")
        if !calendar.isDate(date, equalTo: now, toGranularity: .year) { return detailTimestamp(for: epochSeconds) }
        let time = date.formatted(.dateTime.hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).locale(locale))
        if calendar.isDate(date, inSameDayAs: now) { return "今天 \(time)" }
        if let tomorrow = calendar.date(byAdding: .day, value: 1, to: now),
           calendar.isDate(date, inSameDayAs: tomorrow) { return "明天 \(time)" }
        let day = date.formatted(.dateTime.month(.defaultDigits).day(.defaultDigits).locale(locale))
        return "\(day) \(time)"
    }
}

// MARK: - Attachment Icons

enum AttachmentVisual {
    static func icon(for filename: String, mimeType: String = "") -> (symbol: String, tint: Color) {
        let ext = (filename as NSString).pathExtension.lowercased()
        let mime = mimeType.lowercased()
        if ext == "pdf" || mime.contains("pdf") {
            return ("doc.richtext.fill", Color(red: 0.86, green: 0.22, blue: 0.22))
        }
        if ["png", "jpg", "jpeg", "gif", "webp", "heic", "svg", "bmp"].contains(ext) || mime.hasPrefix("image/") {
            return ("photo.fill", Color(red: 0.15, green: 0.56, blue: 0.90))
        }
        if ["zip", "tar", "gz", "tgz", "rar", "7z", "bz2", "xz"].contains(ext) || mime.contains("zip") || mime.contains("archive") {
            return ("doc.zipper", Color(red: 0.85, green: 0.53, blue: 0.08))
        }
        if ["xls", "xlsx", "csv", "numbers"].contains(ext) || mime.contains("spreadsheet") {
            return ("tablecells.fill", Color(red: 0.06, green: 0.60, blue: 0.40))
        }
        if ["ppt", "pptx", "key"].contains(ext) || mime.contains("presentation") {
            return ("rectangle.on.rectangle.angled", Color(red: 0.88, green: 0.36, blue: 0.14))
        }
        if ["doc", "docx", "pages", "rtf", "txt", "md"].contains(ext) || mime.contains("word") || mime.hasPrefix("text/") {
            return ("doc.text.fill", Color(red: 0.20, green: 0.44, blue: 0.88))
        }
        if ["mp4", "mov", "avi", "mkv", "webm"].contains(ext) || mime.hasPrefix("video/") {
            return ("film.fill", Color(red: 0.54, green: 0.30, blue: 0.88))
        }
        if ["mp3", "wav", "m4a", "flac", "aac"].contains(ext) || mime.hasPrefix("audio/") {
            return ("waveform", Color(red: 0.84, green: 0.24, blue: 0.54))
        }
        if ["swift", "rs", "js", "ts", "py", "json", "xml", "html", "css", "sh"].contains(ext) {
            return ("chevron.left.forwardslash.chevron.right", Color(red: 0.35, green: 0.43, blue: 0.54))
        }
        return ("doc.fill", .secondary)
    }
}

// MARK: - Provider Badges

struct ProviderBadge: View {
    let id: String
    var size: CGFloat = 24

    private var spec: (glyph: String, isSymbol: Bool, color: Color) {
        switch id {
        case "qq": return ("Q", false, Color(red: 0.10, green: 0.54, blue: 0.96))
        case "tencent-enterprise": return ("building.2.fill", true, Color(red: 0.06, green: 0.46, blue: 0.88))
        case "163": return ("163", false, Color(red: 0.84, green: 0.16, blue: 0.18))
        case "126": return ("126", false, Color(red: 0.08, green: 0.60, blue: 0.38))
        case "yeah": return ("Y", false, Color(red: 0.85, green: 0.24, blue: 0.20))
        case "netease-enterprise": return ("briefcase.fill", true, Color(red: 0.78, green: 0.15, blue: 0.18))
        case "gmail", "google-oauth": return ("G", false, Color(red: 0.26, green: 0.52, blue: 0.96))
        case "icloud": return ("icloud.fill", true, Color(red: 0.22, green: 0.64, blue: 0.96))
        case "ali-personal": return ("envelope.fill", true, Color(red: 0.95, green: 0.45, blue: 0.08))
        case "ali-enterprise": return ("building.columns.fill", true, Color(red: 0.90, green: 0.38, blue: 0.06))
        default: return ("server.rack", true, Color(red: 0.38, green: 0.45, blue: 0.54))
        }
    }

    var body: some View {
        let info = spec
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.28, style: .continuous)
                .fill(info.color.opacity(0.14))
            if info.isSymbol {
                Image(systemName: info.glyph)
                    .font(.system(size: size * 0.48, weight: .semibold))
                    .foregroundStyle(info.color)
            } else {
                Text(info.glyph)
                    .font(.system(size: info.glyph.count > 1 ? size * 0.36 : size * 0.50, weight: .bold, design: .rounded))
                    .foregroundStyle(info.color)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

// MARK: - Interactive Controls

struct HoverIconButton: View {
    let label: String
    let systemImage: String
    var tint: Color? = nil
    var hoverTint: Color? = nil
    var isActive: Bool = false
    var size: CGFloat = 28
    var iconSize: CGFloat = 13.5
    var action: () -> Void

    @State private var hovered = false
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @Environment(\.isEnabled) private var isEnabled

    private var foreground: Color {
        if !isEnabled { return Color.secondary.opacity(0.45) }
        if hovered, let hoverTint { return hoverTint }
        if isActive { return tint ?? MailTheme.Colors.accent }
        return tint ?? Color.primary.opacity(0.78)
    }

    private var background: Color {
        guard isEnabled else { return .clear }
        if hovered {
            if let hoverTint { return hoverTint.opacity(0.12) }
            return MailTheme.Colors.hoverFill
        }
        if isActive { return (tint ?? MailTheme.Colors.accent).opacity(0.12) }
        return .clear
    }

    var body: some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.system(size: iconSize, weight: .medium))
                .foregroundStyle(foreground)
                .frame(width: size, height: size)
                .background(background, in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous))
                .contentShape(RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous))
        }
        .buttonStyle(.plain)
        .help(label)
        .accessibilityLabel(label)
        .onHover { value in
            withAnimation(MailTheme.animation(reducedMotion, duration: 0.14)) {
                hovered = value
            }
        }
    }
}

struct HoverPillButton: View {
    let title: String
    let systemImage: String
    var isProminent: Bool = false
    var isActive: Bool = false
    var tint: Color = MailTheme.Colors.accent
    var destructive: Bool = false
    var action: () -> Void

    @State private var hovered = false
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @Environment(\.isEnabled) private var isEnabled

    private var fg: Color {
        if !isEnabled { return .secondary.opacity(0.5) }
        if isProminent { return .white }
        if destructive && hovered { return MailTheme.Colors.danger }
        if isActive { return tint }
        return .primary.opacity(0.86)
    }

    private var bg: Color {
        if isProminent {
            return hovered && isEnabled ? tint.opacity(0.88) : (isEnabled ? tint : tint.opacity(0.45))
        }
        if destructive && hovered && isEnabled { return MailTheme.Colors.dangerSoft }
        if isActive { return tint.opacity(hovered ? 0.18 : 0.12) }
        return hovered && isEnabled ? MailTheme.Colors.hoverFill : .clear
    }

    private var border: Color {
        if isProminent { return .clear }
        if isActive { return tint.opacity(0.28) }
        if destructive && hovered && isEnabled { return MailTheme.Colors.danger.opacity(0.25) }
        return hovered && isEnabled ? MailTheme.Colors.hairline : .clear
    }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: systemImage)
                    .font(.system(size: 12.5, weight: .medium))
                    .accessibilityHidden(true)
                Text(title)
                    .font(.system(size: 12.5, weight: isProminent || isActive ? .semibold : .medium))
                    .lineLimit(1)
            }
            .foregroundStyle(fg)
            .padding(.horizontal, 10)
            .padding(.vertical, 5.5)
            .background(bg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(border, lineWidth: 0.75)
            )
            .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
        }
        .buttonStyle(.plain)
        .onHover { value in
            withAnimation(MailTheme.animation(reducedMotion, duration: 0.14)) {
                hovered = value
            }
        }
    }
}

// MARK: - Status Banner & Empty State

struct MailBanner<Actions: View>: View {
    enum Tone {
        case info, warning, neutral

        var iconColor: Color {
            switch self {
            case .info: MailTheme.Colors.accent
            case .warning: MailTheme.Colors.warning
            case .neutral: .secondary
            }
        }

        var fill: Color {
            switch self {
            case .info: MailTheme.Colors.accentSoft
            case .warning: MailTheme.Colors.warningSoft
            case .neutral: MailTheme.Colors.surfaceSubtle
            }
        }

        var border: Color {
            switch self {
            case .info: MailTheme.Colors.accentBorder
            case .warning: MailTheme.Colors.warning.opacity(0.28)
            case .neutral: MailTheme.Colors.hairline
            }
        }
    }

    let icon: String
    let message: String
    var tone: Tone = .neutral
    @ViewBuilder var actions: () -> Actions

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(tone.iconColor)
                .accessibilityHidden(true)
            Text(message)
                .font(.system(size: 12.5))
                .foregroundStyle(.primary.opacity(0.88))
                .lineLimit(2)
            Spacer(minLength: 8)
            HStack(spacing: 6) {
                actions()
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8.5)
        .background(tone.fill, in: RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                .strokeBorder(tone.border, lineWidth: 0.75)
        )
    }
}

struct MailEmptyState<Actions: View>: View {
    let icon: String
    let title: String
    var subtitle: String? = nil
    @ViewBuilder var actions: () -> Actions

    init(icon: String, title: String, subtitle: String? = nil, @ViewBuilder actions: @escaping () -> Actions = { EmptyView() }) {
        self.icon = icon
        self.title = title
        self.subtitle = subtitle
        self.actions = actions
    }

    var body: some View {
        VStack(spacing: 12) {
            ZStack {
                Circle()
                    .fill(MailTheme.Colors.surfaceMuted)
                    .frame(width: 56, height: 56)
                Image(systemName: icon)
                    .font(.system(size: 24, weight: .light))
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
            }
            VStack(spacing: 4) {
                Text(title)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.primary)
                if let subtitle {
                    Text(subtitle)
                        .font(.system(size: 12.5))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 300)
                }
            }
            actions()
                .padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

// MARK: - Wrapping Flow Layout (for Recipient Tokens)

struct FlowLayout: Layout {
    var horizontalSpacing: CGFloat = 6
    var verticalSpacing: CGFloat = 6
    /// Lets the last subview (e.g. a text field) take the rest of the current row
    /// instead of always wrapping onto a row of its own.
    var lastFillsRow = false

    private func frames(width maxWidth: CGFloat, subviews: Subviews) -> [CGRect] {
        var frames: [CGRect] = []
        var currentX: CGFloat = 0
        var currentY: CGFloat = 0
        var rowHeight: CGFloat = 0

        for (index, subview) in subviews.enumerated() {
            let fills = lastFillsRow && index == subviews.count - 1 && maxWidth.isFinite
            var size: CGSize
            if fills {
                let minWidth = subview.sizeThatFits(ProposedViewSize(width: 0, height: nil)).width
                if currentX > 0 && maxWidth - currentX < minWidth {
                    currentY += rowHeight + verticalSpacing
                    currentX = 0
                    rowHeight = 0
                }
                size = subview.sizeThatFits(ProposedViewSize(width: maxWidth - currentX, height: nil))
                size.width = max(minWidth, maxWidth - currentX)
            } else {
                size = subview.sizeThatFits(ProposedViewSize(width: maxWidth, height: nil))
                if currentX > 0 && currentX + size.width > maxWidth {
                    currentY += rowHeight + verticalSpacing
                    currentX = 0
                    rowHeight = 0
                }
            }
            frames.append(CGRect(x: currentX, y: currentY, width: min(size.width, maxWidth), height: size.height))
            currentX += size.width + horizontalSpacing
            rowHeight = max(rowHeight, size.height)
        }
        return frames
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxWidth = proposal.width ?? .infinity
        let placed = frames(width: maxWidth, subviews: subviews)
        let width = placed.map(\.maxX).max() ?? 0
        let height = placed.map(\.maxY).max() ?? 0
        return CGSize(width: min(width, maxWidth), height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let placed = frames(width: bounds.width, subviews: subviews)
        for (subview, frame) in zip(subviews, placed) {
            subview.place(
                at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                proposal: ProposedViewSize(width: frame.width, height: frame.height)
            )
        }
    }
}

enum Mailbox: Hashable {
    case unified(String)
    case folder(Int64, String, String?)
    case accountOutbox(String)

    var accountID: String? {
        switch self {
        case let .folder(_, account, _), let .accountOutbox(account): account
        case .unified: nil
        }
    }

    var showsAccountBadges: Bool { accountID == nil }

    var role: String? {
        switch self {
        case let .unified(role), let .folder(_, _, role?): role
        case .accountOutbox: "outbox"
        case .folder: nil
        }
    }
}

enum MailFolderPresentation {
    static let unifiedFolders: [(key: String, title: String, icon: String)] = [
        ("inbox", "收件箱", "tray"),
        ("drafts", "草稿", "doc.text"),
        ("outbox", "发件箱", "tray.and.arrow.up"),
        ("archive", "存档", "archivebox"),
        ("sent", "已发送邮件", "paperplane"),
        ("snoozed", "已推迟", "clock"),
        ("trash", "已删除邮件", "trash"),
        ("junk", "垃圾邮件", "xmark.bin"),
    ]

    static func iconName(forRole role: String?, selected: Bool = false) -> String {
        switch role {
        case "inbox": selected ? "tray.fill" : "tray"
        case "drafts": selected ? "doc.text.fill" : "doc.text"
        case "outbox": selected ? "tray.and.arrow.up.fill" : "tray.and.arrow.up"
        case "archive": selected ? "archivebox.fill" : "archivebox"
        case "sent": selected ? "paperplane.fill" : "paperplane"
        case "trash": selected ? "trash.fill" : "trash"
        case "junk": selected ? "xmark.bin.fill" : "xmark.bin"
        case "starred": selected ? "star.fill" : "star"
        case "important": selected ? "bookmark.fill" : "bookmark"
        case "snoozed": selected ? "clock.fill" : "clock"
        default: selected ? "folder.fill" : "folder"
        }
    }

    static func folderTitle(_ folder: FfiFolder, accounts: [FfiAccount]) -> String {
        if let standard = unifiedFolders.first(where: { $0.key == folder.role }) {
            return standard.title
        }
        switch folder.role {
        case "starred": return "已加星标"
        case "important": return "重要邮件"
        default: break
        }
        guard accounts.contains(where: { $0.id == folder.accountId && $0.transport == "gmail_api" }) else {
            return folder.name
        }
        switch folder.name {
        case "CATEGORY_PERSONAL": return "主要"
        case "CATEGORY_SOCIAL": return "社交"
        case "CATEGORY_PROMOTIONS": return "推广"
        case "CATEGORY_UPDATES": return "动态"
        case "CATEGORY_FORUMS": return "论坛"
        case "CHAT": return "聊天记录"
        case "UNREAD": return "未读邮件"
        default: return folder.name
        }
    }
}

extension Color {
    init?(hex: String) {
        let bytes = hex.utf8
        guard bytes.count == 7, bytes.first == 35,
              bytes.dropFirst().allSatisfy({ (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0) }),
              let rgb = UInt32(hex.dropFirst(), radix: 16) else { return nil }
        self.init(red: Double(rgb >> 16) / 255, green: Double((rgb >> 8) & 255) / 255, blue: Double(rgb & 255) / 255)
    }
}
