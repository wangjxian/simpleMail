import SimpleMailCore
import SwiftUI
import Translation

struct TranslationSettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var settings: FfiTranslationSettings?
    @State private var deepLKey = ""
    @State private var llmKey = ""
    @State private var prompt = false
    @State private var sample = "This is a sample email for testing translation."
    @State private var hasDeepLKey = false
    @State private var hasLLMKey = false
    @State private var feedback: SettingsMessage?
    @State private var busy = false
    @State private var clear = false
    @State private var pack: TranslationSession.Configuration?
    @State private var testTask: Task<Void, Never>?
    private let languages = ["zh-Hans", "zh-Hant", "en", "ja", "ko", "fr", "de", "es", "pt", "it", "ru"]

    var body: some View {
        let report: @MainActor @Sendable (String, FeedbackTone) -> Void = { result, tone in
            guard !Task.isCancelled, pack != nil else { return }
            feedback = SettingsMessage(result, tone)
            pack = nil
            busy = false
        }
        Group {
            if let settings = Binding($settings) {
                Form {
                    Section {
                        Picker("目标语言", selection: settings.targetLang) {
                            ForEach(languages, id: \.self) { Text(languageName($0)).tag($0) }
                        }
                        Toggle("同时翻译邮件主题", isOn: settings.translateSubject)
                    } header: {
                        Text("偏好设置")
                    }

                    Section {
                        HStack(spacing: 10) {
                            engineCard(
                                title: "Apple 端侧离线",
                                subtitle: "免费 · 无需联网",
                                id: "apple",
                                icon: "apple.logo",
                                tint: MailTheme.Colors.accent
                            )
                            engineCard(
                                title: "DeepL API",
                                subtitle: "高质量专业译文",
                                id: "deepl",
                                icon: "text.bubble.fill",
                                tint: Color(red: 0.06, green: 0.50, blue: 0.68)
                            )
                            engineCard(
                                title: "LLM / Ollama",
                                subtitle: "OpenAI 兼容接口",
                                id: "llm",
                                icon: "cpu.fill",
                                tint: Color(red: 0.49, green: 0.23, blue: 0.90)
                            )
                        }
                        .padding(.vertical, 4)

                        if settings.wrappedValue.engine == "deepl" {
                            SecureField("DeepL API Key", text: $deepLKey, prompt: hasDeepLKey ? Text("留空则保持不变") : nil)
                            TextField("API 地址（可选，默认官方端点）", text: settings.deeplBaseUrl)
                        } else if settings.wrappedValue.engine == "llm" {
                            TextField("API 地址", text: settings.llmBaseUrl)
                            TextField("模型名称", text: settings.llmModel)
                            SecureField("API Key（按服务要求填写）", text: $llmKey, prompt: hasLLMKey ? Text("留空则保持不变") : nil)
                            DisclosureGroup("自定义提示词", isExpanded: $prompt) {
                                TextField("输入翻译语气或术语偏好…", text: settings.customPrompt, axis: .vertical)
                                    .lineLimit(2...5)
                            }
                        }
                        if settings.wrappedValue.engine != "apple" {
                            ProxyPicker(proxies: store.proxies, selection: settings.proxyId)
                        }
                    } header: {
                        Text("翻译引擎")
                    }

                    Section {
                        TextField("测试文本", text: $sample)
                        if feedback != nil || busy {
                            SettingsFeedback(feedback: feedback, busy: busy)
                        }
                        HStack(spacing: 8) {
                            Button("测试翻译", action: test)
                                .buttonStyle(.bordered)
                                .disabled(busy || sample.isEmpty)
                            Button("清空译文缓存") { clear = true }
                                .buttonStyle(.bordered)
                            Spacer()
                            Button("保存设置") { save() }
                                .buttonStyle(.borderedProminent)
                        }
                    } header: {
                        Text("验证与缓存")
                    }
                }
                .formStyle(.grouped)
                .disabled(busy)
            } else {
                MailEmptyState(icon: "globe", title: "邮件资料库尚未打开")
            }
        }
        .task {
            settings = try? store.engine?.getTranslationSettings()
            hasDeepLKey = (try? KeychainStore.contains("translation:deepl:api_key")) == true
            hasLLMKey = (try? KeychainStore.contains("translation:llm:api_key")) == true
        }
        .translationTask(pack) { @Sendable [sample] session in
            do {
                try await session.prepareTranslation()
                let result = try await session.translate(sample)
                await report(result.targetText, .neutral)
            } catch { await report(message(for: error), .error) }
        }
        .onDisappear {
            testTask?.cancel()
            testTask = nil
            pack = nil
            busy = false
        }
        .confirmationDialog("清空保存的邮件译文？", isPresented: $clear, titleVisibility: .visible) {
            Button("清空译文缓存", role: .destructive) {
                do {
                    try store.engine?.clearTranslationCache()
                    store.clearTranslations()
                    feedback = SettingsMessage("译文缓存已清空", .success)
                } catch { feedback = SettingsMessage(message(for: error), .error) }
            }
        }
    }

    private func engineCard(title: String, subtitle: String, id: String, icon: String, tint: Color) -> some View {
        let selected = settings?.engine == id
        return Button {
            settings?.engine = id
        } label: {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    ZStack {
                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                            .fill(selected ? tint.opacity(0.16) : MailTheme.Colors.surfaceMuted)
                            .frame(width: 28, height: 28)
                        Image(systemName: icon)
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(selected ? tint : .secondary)
                            .accessibilityHidden(true)
                    }
                    Spacer()
                    if selected {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.system(size: 14))
                            .foregroundStyle(MailTheme.Colors.accent)
                            .accessibilityHidden(true)
                    }
                }

                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Text(subtitle)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            .padding(11)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                selected ? MailTheme.Colors.accentSoft : MailTheme.Colors.surfaceElevated,
                in: RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                    .strokeBorder(selected ? MailTheme.Colors.accent : MailTheme.Colors.border, lineWidth: selected ? 1.5 : 0.75)
            )
            .contentShape(RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    @discardableResult
    private func save(showFeedback: Bool = true) -> Bool {
        guard let engine = store.engine, let settings else { return false }
        do {
            if !deepLKey.isEmpty {
                try KeychainStore.set(deepLKey, for: "translation:deepl:api_key")
                deepLKey = ""
                hasDeepLKey = true
            }
            if !llmKey.isEmpty {
                try KeychainStore.set(llmKey, for: "translation:llm:api_key")
                llmKey = ""
                hasLLMKey = true
            }
            try engine.saveTranslationSettings(settings: settings)
            store.clearTranslations()
            if showFeedback { feedback = SettingsMessage("已保存", .success) }
            return true
        } catch {
            feedback = SettingsMessage(message(for: error), .error)
            return false
        }
    }

    private func test() {
        guard !busy, let engine = store.engine else { return }
        feedback = nil
        guard save(showFeedback: false) else { return }
        busy = true
        testTask = Task {
            defer {
                if !Task.isCancelled {
                    testTask = nil
                    if pack == nil { busy = false }
                }
            }
            do {
                let result = try await engine.testTranslation(sampleText: sample)
                guard !Task.isCancelled else { return }
                feedback = SettingsMessage(result, .neutral)
            } catch MailError.LanguagePackMissing(let source, let target) {
                guard !Task.isCancelled else { return }
                pack = TranslationSession.Configuration(source: Locale.Language(identifier: source), target: Locale.Language(identifier: target))
            } catch {
                guard !Task.isCancelled else { return }
                feedback = SettingsMessage(message(for: error), .error)
            }
        }
    }
}
