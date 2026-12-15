import SwiftUI
import WidgetKit

private struct Entry: TimelineEntry {
    let date = Date()
    var count: Int64?
}

private struct Provider: TimelineProvider {
    func placeholder(in context: Context) -> Entry { Entry() }

    func getSnapshot(in context: Context, completion: @escaping (Entry) -> Void) {
        completion(context.isPreview ? Entry() : current)
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<Entry>) -> Void) {
        completion(Timeline(entries: [current], policy: .after(.now.addingTimeInterval(3600))))
    }

    private var current: Entry { Entry(count: UnreadSnapshot.container.flatMap(UnreadSnapshot.read)) }
}

@main
struct UnreadWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: UnreadSnapshot.kind, provider: Provider()) { entry in
            VStack(alignment: .leading) {
                Label("收件箱未读", systemImage: "envelope")
                Text(entry.count?.formatted() ?? "—").font(.largeTitle.bold())
                    .minimumScaleFactor(0.5).lineLimit(1).privacySensitive()
                Spacer()
                Label("写邮件", systemImage: "square.and.pencil").foregroundStyle(.tint)
            }
            .containerBackground(.background, for: .widget)
            .widgetURL(UnreadSnapshot.compose)
        }
        .configurationDisplayName("SimpleMail")
        .description("查看当前邮箱或统一收件箱未读数，轻点写邮件。")
        .supportedFamilies([.systemSmall])
    }
}
