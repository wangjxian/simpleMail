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
    @State private var feedback = ""
    @State private var busy = false
    @State private var clear = false
    @State private var pack: TranslationSession.Configuration?
    private let languages = ["zh-Hans", "zh-Hant", "en", "ja", "ko", "fr", "de", "es", "pt", "it", "ru"]

    var body: some View {
        let report: @MainActor @Sendable (String) -> Void = { result in
            feedback = result
            busy = false
        }
        Group {
            if settings != nil {
                Form {
                    Picker("目标语言", selection: binding(\.targetLang)) {
                        ForEach(languages, id: \.self) { Text(languageName($0)).tag($0) }
                    }
                    Section("翻译引擎") {
                        HStack {
                            engineCard("Apple 端侧本地离线", "apple", "apple.logo")
                            engineCard("DeepL API", "deepl", "text.bubble")
                            engineCard("OpenAI 兼容 / Ollama", "llm", "server.rack")
                        }
                        if settings?.engine == "deepl" {
                            SecureField("DeepL API Key", text: $deepLKey)
                            TextField("API 地址（可留空）", text: binding(\.deeplBaseUrl))
                        } else if settings?.engine == "llm" {
                            TextField("API 地址", text: binding(\.llmBaseUrl))
                            TextField("模型", text: binding(\.llmModel))
                            SecureField("API Key（按服务要求填写）", text: $llmKey)
                            DisclosureGroup("自定义提示词", isExpanded: $prompt) {
                                TextField("翻译偏好", text: binding(\.customPrompt), axis: .vertical).lineLimit(2...5)
                            }
                        }
                        if settings?.engine != "apple" {
                            ProxyPicker(proxies: store.proxies, selection: binding(\.proxyId))
                        }
                        Toggle("同时翻译邮件主题", isOn: binding(\.translateSubject))
                    }
                    Section("测试翻译") {
                        TextField("测试文本", text: $sample)
                        SettingsFeedback(text: feedback, busy: busy)
                        HStack {
                            Button("测试翻译", action: test).disabled(busy || sample.isEmpty)
                            Button("清空译文缓存") { clear = true }
                            Spacer()
                            Button("保存设置") { save() }.buttonStyle(.borderedProminent)
                        }
                    }
                }
                .formStyle(.grouped)
            } else {
                ContentUnavailableView("邮件资料库尚未打开", systemImage: "tray")
            }
        }
        .task { settings = try? store.engine?.getTranslationSettings() }
        .translationTask(pack) { @Sendable [sample] session in
            do {
                try await session.prepareTranslation()
                let result = try await session.translate(sample)
                await report(result.targetText)
            } catch { await report(message(for: error)) }
        }
        .confirmationDialog("清空保存的邮件译文？", isPresented: $clear) {
            Button("清空译文缓存", role: .destructive) {
                do { try store.engine?.clearTranslationCache(); store.translations.removeAll(); feedback = "译文缓存已清空" }
                catch { feedback = message(for: error) }
            }
        }
    }

    private func binding<Value>(_ key: WritableKeyPath<FfiTranslationSettings, Value>) -> Binding<Value> {
        Binding(get: { settings![keyPath: key] }, set: { settings?[keyPath: key] = $0 })
    }

    private func engineCard(_ name: String, _ id: String, _ icon: String) -> some View {
        Button {
            settings?.engine = id
        } label: {
            VStack(spacing: 6) { Image(systemName: icon); Text(name).font(.caption) }
                .frame(maxWidth: .infinity).padding(9)
                .background(settings?.engine == id ? Color.accentColor.opacity(0.15) : Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
    }

    @discardableResult
    private func save() -> Bool {
        guard let engine = store.engine, let settings else { return false }
        do {
            if !deepLKey.isEmpty { try KeychainStore.set(deepLKey, for: "translation:deepl:api_key"); deepLKey = "" }
            if !llmKey.isEmpty { try KeychainStore.set(llmKey, for: "translation:llm:api_key"); llmKey = "" }
            try engine.saveTranslationSettings(settings: settings)
            store.translations.removeAll()
            feedback = "已保存"
            return true
        } catch { feedback = message(for: error); return false }
    }

    private func test() {
        guard save(), let engine = store.engine else { return }
        busy = true
        Task {
            do {
                feedback = try await engine.testTranslation(sampleText: sample)
            } catch MailError.LanguagePackMissing(let source, let target) {
                let next = TranslationSession.Configuration(source: Locale.Language(identifier: source), target: Locale.Language(identifier: target))
                if pack == next { pack?.invalidate() } else { pack = next }
                return
            } catch { feedback = message(for: error) }
            busy = false
        }
    }
}
