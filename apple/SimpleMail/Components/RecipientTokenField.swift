import SimpleMailCore
import SwiftUI

private struct TokenItem: Identifiable {
    let address: FfiAddress
    var id: String { address.email.lowercased() }
}

struct RecipientTokenField: View {
    let title: String
    @Binding var addresses: [FfiAddress]
    let engine: SimpleMailEngine?
    @Binding var entry: String
    @FocusState private var focused: Bool
    @State private var suggestions: [FfiContact] = []
    @State private var showSuggestions = false

    private var tokens: [TokenItem] {
        var seen = Set<String>()
        return addresses.map(TokenItem.init).filter { seen.insert($0.id).inserted }
    }

    var body: some View {
        LabeledContent(title) {
            VStack(alignment: .leading, spacing: 4) {
                if !addresses.isEmpty {
                    ScrollView(.horizontal) {
                        HStack(spacing: 4) {
                            ForEach(tokens) { token in
                                let address = token.address
                                HStack(spacing: 4) {
                                    Text(address.name.isEmpty ? address.email : address.name).lineLimit(1)
                                    Button {
                                        addresses.removeAll { $0.email.lowercased() == token.id }
                                    } label: { Image(systemName: "xmark").font(.caption2) }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel("移除 \(address.email)")
                                }
                                .padding(.horizontal, 8).padding(.vertical, 4)
                                .foregroundStyle(validEmail(address.email) ? Color.primary : .red)
                                .background(.quaternary, in: Capsule())
                            }
                        }
                    }
                    .scrollIndicators(.hidden)
                }
                TextField("输入邮箱地址", text: $entry)
                    .textFieldStyle(.plain)
                    .focused($focused)
                    .onSubmit { commit() }
                    .onChange(of: focused) { _, value in
                        if !value { commit() }
                    }
                    .onChange(of: entry) { _, value in
                        if value.contains(where: { ",;，；\n".contains($0) }) {
                            commit()
                        } else {
                            suggestions = value.isEmpty ? [] : ((try? engine?.autocompleteContacts(query: value, limit: 6)) ?? [])
                        }
                    }
                if focused && !suggestions.isEmpty {
                    Button("联系人建议", systemImage: "person.crop.circle.badge.plus") { showSuggestions.toggle() }
                        .buttonStyle(.link).font(.caption)
                        .popover(isPresented: $showSuggestions, arrowEdge: .bottom) {
                            VStack(alignment: .leading, spacing: 0) {
                                ForEach(suggestions, id: \.email) { contact in
                                    Button(contact.displayName.isEmpty ? contact.email : "\(contact.displayName) <\(contact.email)>") {
                                        entry = ""
                                        add(FfiAddress(email: contact.email, name: contact.displayName))
                                        showSuggestions = false
                                    }
                                    .buttonStyle(.plain).padding(8)
                                }
                            }
                            .padding(4)
                        }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func commit() {
        let incoming = splitAddresses(entry)
        entry = ""
        for address in incoming { add(address) }
    }

    private func add(_ address: FfiAddress) {
        if !addresses.contains(where: { $0.email.caseInsensitiveCompare(address.email) == .orderedSame }) {
            addresses.append(address)
        }
    }
}

func validEmail(_ value: String) -> Bool {
    value.range(of: #"^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$"#, options: .regularExpression) != nil
}

func splitAddresses(_ value: String) -> [FfiAddress] {
    value.split(whereSeparator: { ",;，；\n".contains($0) }).compactMap {
        let text = $0.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        if let start = text.firstIndex(of: "<"), text.hasSuffix(">") {
            return FfiAddress(email: String(text[text.index(after: start)..<text.index(before: text.endIndex)]), name: String(text[..<start]).trimmingCharacters(in: .whitespaces))
        }
        return FfiAddress(email: text, name: "")
    }
}
