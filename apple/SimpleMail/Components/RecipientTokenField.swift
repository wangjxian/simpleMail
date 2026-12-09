import SimpleMailCore
import SwiftUI

private struct TokenItem: Identifiable {
    let address: FfiAddress
    var id: String { address.email.lowercased() }
}

struct RecipientTokenField<Trailing: View>: View {
    let title: String
    @Binding var addresses: [FfiAddress]
    let engine: SimpleMailEngine?
    @Binding var entry: String
    @ViewBuilder var trailing: () -> Trailing
    @FocusState private var focused: Bool
    @State private var suggestions: [FfiContact] = []

    init(
        title: String,
        addresses: Binding<[FfiAddress]>,
        engine: SimpleMailEngine?,
        entry: Binding<String>,
        @ViewBuilder trailing: @escaping () -> Trailing = { EmptyView() }
    ) {
        self.title = title
        self._addresses = addresses
        self.engine = engine
        self._entry = entry
        self.trailing = trailing
    }

    private var tokens: [TokenItem] {
        var seen = Set<String>()
        return addresses.map(TokenItem.init).filter { seen.insert($0.id).inserted }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 10) {
                Text(title)
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
                    .frame(width: 56, alignment: .leading)
                    .padding(.top, 3)

                VStack(alignment: .leading, spacing: 6) {
                    FlowLayout(horizontalSpacing: 6, verticalSpacing: 5, lastFillsRow: true) {
                        ForEach(tokens) { token in
                            recipientChip(token)
                        }
                        // Changing the placeholder while focused restarts AppKit text editing during layout.
                        TextField("输入邮箱地址，回车或逗号分隔", text: $entry)
                            .textFieldStyle(.plain)
                            .font(.system(size: 13))
                            .frame(minWidth: addresses.isEmpty ? 160 : 120, maxWidth: .infinity, alignment: .leading)
                            .padding(.vertical, 3)
                            .focused($focused)
                            .onSubmit { commit() }
                            .onChange(of: focused) { _, value in
                                if !value {
                                    commit()
                                    suggestions = []
                                }
                            }
                            .onChange(of: entry) { _, value in
                                if value.contains(where: { ",;，；\n".contains($0) }) {
                                    commit()
                                    suggestions = []
                                } else {
                                    suggestions = value.trimmingCharacters(in: .whitespaces).isEmpty
                                        ? []
                                        : ((try? engine?.autocompleteContacts(query: value, limit: 6)) ?? [])
                                }
                            }
                    }

                    if focused && !suggestions.isEmpty {
                        suggestionList
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                trailing()
                    .padding(.top, 2)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 8)
        }
    }

    private func recipientChip(_ token: TokenItem) -> some View {
        let address = token.address
        let valid = validEmail(address.email)
        let label = address.name.isEmpty ? address.email : address.name

        return HStack(spacing: 5) {
            if !valid {
                Image(systemName: "exclamationmark.circle.fill")
                    .font(.system(size: 10.5))
                    .foregroundStyle(MailTheme.Colors.danger)
                    .accessibilityHidden(true)
            }
            Text(label)
                .font(.system(size: 12, weight: .medium))
                .lineLimit(1)
            Button {
                addresses.removeAll { $0.email.lowercased() == token.id }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(valid ? Color.secondary : MailTheme.Colors.danger)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("移除 \(address.email)")
        }
        .foregroundStyle(valid ? .primary : MailTheme.Colors.danger)
        .padding(.horizontal, 9)
        .padding(.vertical, 3.5)
        .background(
            valid ? MailTheme.Colors.accentSoft : MailTheme.Colors.dangerSoft,
            in: Capsule()
        )
        .overlay(
            Capsule()
                .strokeBorder(valid ? MailTheme.Colors.accentBorder : MailTheme.Colors.danger.opacity(0.45), lineWidth: 0.75)
        )
        .help(valid ? address.email : "邮箱格式无效：\(address.email)")
    }

    private var suggestionList: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(suggestions, id: \.email) { contact in
                ContactSuggestionRow(contact: contact) {
                    entry = ""
                    suggestions = []
                    add(FfiAddress(email: contact.email, name: contact.displayName))
                }
            }
        }
        .padding(4)
        .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
        )
        .shadow(color: .black.opacity(0.08), radius: 10, y: 4)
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

private struct ContactSuggestionRow: View {
    let contact: FfiContact
    let select: () -> Void
    @State private var hovered = false

    var body: some View {
        Button(action: select) {
            HStack(spacing: 8) {
                SenderAvatar(name: contact.displayName, email: contact.email, size: 22)
                VStack(alignment: .leading, spacing: 1) {
                    if !contact.displayName.isEmpty {
                        Text(contact.displayName)
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.primary)
                    }
                    Text(contact.email)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(
                hovered ? MailTheme.Colors.hoverFill : .clear,
                in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous))
        }
        .buttonStyle(.plain)
        .onHover { hovered = $0 }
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
