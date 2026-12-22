/**
 * 条目流屏：日期分节、未读圆点、大写源名、摘要与首图，Reeder 列表风格。
 */
import { RssEntrySummary } from 'liblokiworkspace.so'
import { formatTime, groupEntriesByDay, isStarred, isUnread, RssDayGroup } from './RssModel'
import {
  RSS_BACKGROUND, RSS_FAINT, RSS_MUTED, RSS_PLACEHOLDER, RSS_SELECTED, RSS_TEXT, RSS_TITLE
} from './RssTheme'

@Component
export struct RssEntriesScreen {
  @Prop title: string = 'Unread'
  @Prop entries: RssEntrySummary[] = []
  @Prop hasMore: boolean = false
  @Prop updating: boolean = false
  @Prop pendingFeeds: number = 0
  @Prop unreadOnly: boolean = true
  @Prop starredOnly: boolean = false
  onBack: () => void = () => {}
  onMarkAllRead: () => void = () => {}
  onSearch: (query: string) => void = () => {}
  onToggleUnread: () => void = () => {}
  onToggleStarred: () => void = () => {}
  onOpen: (entry: RssEntrySummary) => void = () => {}
  onReachEnd: () => void = () => {}
  onRefresh: () => void = () => {}

  @Builder
  private dayHeader(label: string) {
    Text(label)
      .fontSize(11)
      .fontWeight(FontWeight.Medium)
      .fontColor(RSS_MUTED)
      .letterSpacing(1.2)
      .width('100%')
      .padding({ left: 26, top: 12, bottom: 6 })
  }

  @Builder
  private entryRow(entry: RssEntrySummary) {
    Row() {
      Column() {
        if (isUnread(entry)) {
          Circle({ width: 8, height: 8 }).fill(RSS_MUTED)
        }
      }
      .width(22)
      .height(22)
      .justifyContent(FlexAlign.Center)

      Column() {
        Row() {
          Text((entry.feed_title ?? entry.feed_id).toUpperCase())
            .fontSize(10)
            .fontWeight(FontWeight.Medium)
            .fontColor(RSS_FAINT)
            .letterSpacing(1)
            .layoutWeight(1)
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
          if (isStarred(entry)) {
            Text('★')
              .fontSize(11)
              .fontColor(RSS_FAINT)
              .margin({ right: 6 })
          }
          Text(formatTime(entry.date))
            .fontSize(11)
            .fontColor(RSS_FAINT)
        }
        .width('100%')

        Text(entry.title)
          .fontSize(15)
          .fontWeight(isUnread(entry) ? FontWeight.Medium : FontWeight.Regular)
          .fontColor(isUnread(entry) ? RSS_TEXT : RSS_MUTED)
          .lineHeight(20)
          .maxLines(3)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
          .width('100%')
          .margin({ top: 4 })

        if (entry.summary) {
          Text(entry.summary)
            .fontSize(12)
            .fontColor(RSS_FAINT)
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
            .width('100%')
            .margin({ top: 3 })
        }
      }
      .layoutWeight(1)
      .alignItems(HorizontalAlign.Start)

      if (entry.thumbnail) {
        Image(entry.thumbnail)
          .width(62)
          .height(62)
          .borderRadius(8)
          .objectFit(ImageFit.Cover)
          .margin({ left: 10 })
          .backgroundColor(RSS_PLACEHOLDER)
      }
    }
    .width('100%')
    .padding({ left: 12, right: 12, top: 13, bottom: 13 })
    .onClick(() => this.onOpen(entry))
  }

  build() {
    Column() {
      Row() {
        Text('←')
          .fontSize(20)
          .fontColor(RSS_TEXT)
          .onClick(() => this.onBack())
        Text(this.title)
          .fontSize(26)
          .fontWeight(FontWeight.Bold)
          .fontColor(RSS_TEXT)
          .layoutWeight(1)
          .margin({ left: 12 })
          .maxLines(1)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
        Text('✓')
          .fontSize(19)
          .fontColor(RSS_MUTED)
          .onClick(() => this.onMarkAllRead())
        Text('⌕')
          .fontSize(20)
          .fontColor(RSS_MUTED)
          .margin({ left: 22 })
          .onClick(() => this.onSearch(''))
      }
      .width('100%')
      .padding({ left: 20, right: 24, top: 16 })

      if (this.updating) {
        Row() {
          Circle({ width: 6, height: 6 }).fill(RSS_MUTED)
          Text(`更新中 · 剩余 ${this.pendingFeeds} 个订阅`)
            .fontSize(11)
            .fontColor(RSS_MUTED)
            .margin({ left: 8 })
        }
        .width('100%')
        .padding({ left: 26, top: 6 })
      }

      List() {
        ForEach(groupEntriesByDay(this.entries), (group: RssDayGroup) => {
          ListItemGroup({ header: this.dayHeader(group.label) }) {
            ForEach(group.entries, (entry: RssEntrySummary) => {
              ListItem() {
                this.entryRow(entry)
              }
            }, (entry: RssEntrySummary) => entry.id)
          }
        }, (group: RssDayGroup) => group.label)

        if (this.hasMore) {
          ListItem() {
            Text('继续加载…')
              .fontSize(12)
              .fontColor(RSS_FAINT)
              .width('100%')
              .textAlign(TextAlign.Center)
              .padding(16)
              .onAppear(() => this.onReachEnd())
          }
        }
      }
      .layoutWeight(1)
      .scrollBar(BarState.Off)
      .divider({ strokeWidth: 0.5, color: RSS_BACKGROUND, startMargin: 26, endMargin: 12 })
      .onReachEnd(() => this.onReachEnd())

      Row() {
        Text(this.starredOnly ? '★' : '☆')
          .fontSize(19)
          .fontColor(RSS_MUTED)
          .onClick(() => this.onToggleStarred())
        Row() {
          Circle({ width: 7, height: 7 }).fill(this.unreadOnly ? RSS_TEXT : RSS_MUTED)
          Text('UNREAD')
            .fontSize(10)
            .fontWeight(FontWeight.Medium)
            .fontColor(this.unreadOnly ? RSS_TEXT : RSS_MUTED)
            .letterSpacing(1)
            .margin({ left: 7 })
        }
        .padding({ left: 14, right: 14, top: 8, bottom: 8 })
        .borderRadius(16)
        .backgroundColor(RSS_SELECTED)
        .onClick(() => this.onToggleUnread())
        Text('≡')
          .fontSize(19)
          .fontColor(RSS_MUTED)
          .onClick(() => this.onRefresh())
      }
      .width('100%')
      .height(64)
      .justifyContent(FlexAlign.SpaceAround)
      .alignItems(VerticalAlign.Center)
    }
    .width('100%')
    .height('100%')
    .backgroundColor(RSS_BACKGROUND)
  }
}
