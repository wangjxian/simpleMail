import Foundation
import SimpleMailCore

private func summary(_ m: FfiMessageSummary) -> [String: Any] {
    ["id": m.id, "account": m.accountId, "from": m.fromAddr, "subject": m.subject,
     "receivedAt": m.receivedAt, "unread": !m.isRead, "starred": m.isStarred,
     "hasAttachments": m.hasAttachments, "snippet": String(m.snippet.prefix(300))]
}

private func draftSummary(_ d: FfiDraft) -> [String: Any] {
    ["id": d.id, "account": d.input.accountId, "to": d.input.to.map(\.email),
     "subject": d.input.subject, "updatedAt": d.updatedAt]
}

private func pageResult(_ page: MessagePage, account: String) -> [String: Any] {
    var result: [String: Any] = ["items": page.items.filter { $0.accountId == account }.map(summary),
                                 "hasMore": page.hasMore]
    if let cursor = page.nextCursor {
        result["cursor"] = "\(cursor.receivedAt):\(cursor.id)"
    }
    return result
}

extension AppStore {
    func agentAction(_ r: AgentRequest, account: FfiAccount) async throws -> [String: Any] {
        guard let engine else { throw AppError("邮件资料库尚未打开") }
        let aid = account.id
        let limit = r.limit ?? 20
        guard (1...100).contains(limit) else { throw AppError("limit 应为 1 至 100") }
        var cursor: MessagePageCursor?
        if let value = r.cursor {
            let parts = value.split(separator: ":", omittingEmptySubsequences: false)
            guard parts.count == 2, let time = Int64(parts[0]), let id = Int64(parts[1]), id > 0,
                  r.command == "list" || (r.command == "search" && r.remote != true)
            else { throw AppError("无效的分页游标") }
            cursor = MessagePageCursor(receivedAt: time, id: id)
        }
        switch r.command {
        case "folders":
            return ["items": try engine.listFolders(accountId: aid).map { f -> [String: Any] in
                ["id": f.id, "name": f.name, "role": f.role ?? "", "unread": f.unread, "total": f.total]
            }]
        case "list":
            let folders = try engine.listFolders(accountId: aid)
            guard let folder = folders.first(where: { f in r.folder.map { f.id == $0 } ?? (f.role == "inbox") })
            else { throw AppError("找不到该账户的文件夹") }
            let filter = FfiMessageListFilter(focus: .all, unreadOnly: r.unread == true, starredOnly: false,
                                              hasAttachments: false, senderAddr: nil, groupedThreads: false)
            return try pageResult(engine.listMessagesPage(scope: .folder(folderId: folder.id),
                filter: filter, cursor: cursor, limit: limit), account: aid)
        case "search":
            guard let query = r.query?.trimmingCharacters(in: .whitespacesAndNewlines), !query.isEmpty, query.utf8.count <= 4096
            else { throw AppError("请提供不超过 4096 字节的搜索词") }
            if r.remote == true {
                guard !account.syncPaused else { throw AppError("账户同步已暂停") }
                let found = try await engine.searchRemote(query: query, accountId: aid)
                let matches = found.matches.filter { $0.accountId == aid && (r.unread != true || !$0.isRead) }
                return ["items": matches.prefix(Int(limit)).map(summary),
                        "hasMore": found.hasMore || matches.count > Int(limit),
                        "warnings": found.warnings.map { String(describing: $0.kind) }]
            }
            let page = try await Task.detached {
                try engine.searchLocal(query: query, accountId: aid, unreadOnly: r.unread == true,
                                       hasAttachments: false, limit: limit, cursor: cursor)
            }.value
            return pageResult(page, account: aid)
        case "draft-list":
            return ["items": try engine.listDrafts(accountId: aid).map(draftSummary)]
        case "draft-create":
            guard let to = r.to, let subject = r.subject else { throw AppError("请提供收件人和主题") }
            return try saveAgentDraft(engine, account: aid, to: to, subject: subject, body: r.body)
        case "draft-get", "draft-send":
            // getDraft also returns queued drafts, which must not be opened for a second send.
            guard let id = r.id, let draft = try engine.listDrafts(accountId: aid).first(where: { $0.id == id })
            else { throw AppError("找不到该账户的可编辑草稿") }
            if r.command == "draft-get" {
                var result = draftSummary(draft)
                result["bodyHtml"] = draft.input.bodyHtml
                result["cc"] = draft.input.cc.map(\.email)
                result["bcc"] = draft.input.bcc.map(\.email)
                result["attachments"] = draft.input.attachments.map(\.filename)
                return result
            }
            guard let openMain, let openCompose else { throw AppError("请先打开 SimpleMail 主窗口") }
            if inlineCompose?.draftID == id {
                openMain()
            } else {
                let editor = try composeWindows.values.first { $0.draftID == id } ?? ComposeDraftState(store: self, draftID: id)
                composeWindows[editor.token] = editor
                openCompose(ComposeWindowTarget(token: editor.token, draftID: id))
            }
            return ["id": id, "state": "awaiting_user"]
        case "outbox":
            return ["items": try engine.listOutbox(accountId: aid).map { item -> [String: Any] in
                ["id": item.id, "subject": item.subject, "state": item.state,
                 "draftId": item.draftId as Any, "sendAfter": item.sendAfter]
            }]
        default: break
        }

        guard let id = r.id, id > 0, try engine.messageSummary(messageId: id)?.accountId == aid
        else { throw AppError("找不到该账户的邮件") }
        switch r.command {
        case "thread":
            return ["items": try engine.listThreadMessages(messageId: id).filter { $0.accountId == aid }.map(summary)]
        case "read", "reply", "attachment":
            let detail = try await engine.loadMessageDetail(accountId: aid, messageId: id)
            try agentAccess.authorize(r)
            if r.command == "reply" {
                let subject = detail.summary.subject
                return try saveAgentDraft(engine, account: aid, to: [detail.summary.fromAddr],
                    subject: subject.lowercased().hasPrefix("re:") ? subject : "Re: " + subject,
                    body: r.body, replyingTo: detail.rfcMessageId)
            }
            if r.command == "attachment" {
                guard let attachment = detail.attachments.first(where: { $0.id == r.attachment })
                else { throw AppError("找不到该邮件的附件") }
                let maxSize = 25 * 1024 * 1024
                guard attachment.size <= maxSize else { throw AppError("附件超过 25 MiB") }
                let path = try await engine.downloadAttachment(accountId: aid, attachmentId: attachment.id)
                let encoded = try await Task.detached {
                    let file = try FileHandle(forReadingFrom: URL(fileURLWithPath: path))
                    defer { try? file.close() }
                    let data = try file.read(upToCount: maxSize + 1) ?? Data()
                    guard data.count <= maxSize else { throw AppError("附件超过 25 MiB") }
                    return data.base64EncodedString()
                }.value
                return ["data": encoded]
            }
            var result = summary(detail.summary)
            result["to"] = detail.to.map(\.email)
            result["cc"] = detail.cc.map(\.email)
            let text = detail.plainText.prefix(64_000)
            result["body"] = String(text)
            result["truncated"] = text.endIndex != detail.plainText.endIndex
            result["attachments"] = detail.attachments.map { a -> [String: Any] in
                ["id": a.id, "filename": a.filename, "mimeType": a.mimeType, "size": a.size]
            }
            return result
        case "mark-read", "mark-unread":
            try engine.markMessagesRead(messageIds: [id], isRead: r.command == "mark-read")
        case "star", "unstar":
            try engine.setMessagesStarred(messageIds: [id], isStarred: r.command == "star")
        case "archive":
            try engine.archiveMessages(messageIds: [id])
        case "move":
            guard let folder = try engine.listFolders(accountId: aid).first(where: { $0.id == r.folder }),
                  folder.role != "trash", folder.role != "junk" else { throw AppError("不允许的目标文件夹") }
            try engine.moveMessages(messageIds: [id], toFolderId: folder.id)
        case "trash":
            try engine.trashMessages(messageIds: [id])
        default: throw AppError("未知命令")
        }
        refresh()
        return ["id": id, "state": "applied_locally"]
    }

    private func saveAgentDraft(_ engine: SimpleMailEngine, account: String, to: [String], subject: String,
                                body: String?, replyingTo: String? = nil) throws -> [String: Any] {
        guard !to.isEmpty, to.allSatisfy({ validEmail($0) && !$0.contains(",") && !$0.contains(";")
            && $0.rangeOfCharacter(from: .controlCharacters) == nil }),
              subject.rangeOfCharacter(from: .newlines) == nil, replyingTo?.rangeOfCharacter(from: .newlines) == nil,
              let body, !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw AppError("请检查收件人、主题和正文") }
        let input = FfiComposeInput(accountId: account, to: to.map { FfiAddress(email: $0, name: "") },
            cc: [], bcc: [], subject: subject, bodyHtml: escapeHTML(body).replacingOccurrences(of: "\n", with: "<br>"),
            importance: "normal", inReplyTo: replyingTo, referencesHdr: replyingTo, attachments: [])
        let draft = try engine.saveDraft(draftId: nil, input: input)
        refresh()
        return draftSummary(draft)
    }
}
