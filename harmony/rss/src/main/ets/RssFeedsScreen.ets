/**
 * 订阅列表屏：Reeder 风格侧栏的手机化——大标题、未读汇总行、标签分组与源计数。
 */
import { RssFeed, RssStatus } from 'liblokiworkspace.so'
import { feedDisplayName, formatSyncLabel, groupFeedsByTag, RssTagGroup } from './RssModel'
import {
  RSS_BACKGROUND, RSS_FAINT, RSS_MUTED, RSS_SELECTED, RSS_SURFACE, RSS_TEXT
} from './RssTheme'

@Component
export struct RssFeedsScreen {
  @Prop feeds: RssFeed[] = []
  @Prop status: RssStatus | undefined = undefined
  onRefresh: () => void = () => {}
  onOpenUnread: () => void = () => {}
  onOpenFeed: (feed: RssFeed) => void = () => {}
  @State private collapsed: string[] = []

  private isCollapsed(tag: string): boolean {
    return this.collapsed.includes(tag)
  }

  private toggle(tag: string): void {
    this.collapsed = this.isCollapsed(tag)
      ? this.collapsed.filter(item => item !== tag)
      : this.collapsed.concat([tag])
  }

  @Builder
  private feedRow(feed: RssFeed, indent: boolean) {
    Row() {
      Row()
        .width(20)
        .height(20)
        .borderRadius(5)
        .backgroundColor(RSS_SELECTED)
      Text(feedDisplayName(feed))
        .fontSize(14)
        .fontColor(RSS_TEXT)
        .layoutWeight(1)
        .margin({ left: 10 })
        .maxLines(1)
        .textOverflow({ overflow: TextOverflow.Ellipsis })
      if (feed.unread_count > 0) {
        Text(`${feed.unread_count}`)
          .fontSize(13)
          .fontColor(RSS_MUTED)
      }
    }
    .width('100%')
    .padding({ left: indent ? 38 : 14, right: 14, top: 8, bottom: 8 })
    .onClick(() => this.onOpenFeed(feed))
  }

  @Builder
  private tagGroup(group: RssTagGroup) {
    Column() {
      Row() {
        Text(this.isCollapsed(group.tag) ? '›' : '⌄')
          .fontSize(14)
          .fontColor(RSS_MUTED)
          .width(16)
        Text(group.tag)
          .fontSize(15)
          .fontColor(RSS_TEXT)
          .layoutWeight(1)
          .margin({ left: 6 })
        Text(`${group.unread}`)
          .fontSize(13)
          .fontColor(RSS_MUTED)
      }
      .width('100%')
      .padding({ left: 14, right: 14, top: 9, bottom: 9 })
      .onClick(() => this.toggle(group.tag))

      if (!this.isCollapsed(group.tag)) {
        ForEach(group.feeds, (feed: RssFeed) => {
          this.feedRow(feed, true)
        }, (feed: RssFeed) => feed.id)
      }
    }
    .width('100%')
  }

  build() {
    Column() {
      Row() {
        Blank()
        Text('⟳')
          .fontSize(20)
          .fontColor(RSS_MUTED)
          .onClick(() => this.onRefresh())
      }
      .width('100%')
      .padding({ left: 22, right: 22, top: 16 })

      Column() {
        Text('Feeds')
          .fontSize(34)
          .fontWeight(FontWeight.Bold)
          .fontColor(RSS_TEXT)
        Text(formatSyncLabel(this.status?.update?.last_update))
          .fontSize(12)
          .fontColor(RSS_MUTED)
          .margin({ top: 4 })
      }
      .width('100%')
      .alignItems(HorizontalAlign.Start)
      .padding({ left: 24, right: 24, top: 16, bottom: 18 })

      Scroll() {
        Column() {
          Row() {
            Text('Unread')
              .fontSize(16)
              .fontWeight(FontWeight.Medium)
              .fontColor(RSS_TEXT)
              .layoutWeight(1)
            Text(`${this.status?.unread_count ?? 0}`)
              .fontSize(14)
              .fontColor(RSS_MUTED)
          }
          .width('100%')
          .padding({ left: 14, right: 14, top: 12, bottom: 12 })
          .borderRadius(10)
          .backgroundColor(RSS_SELECTED)
          .onClick(() => this.onOpenUnread())

          Text('TAGS')
            .fontSize(11)
            .fontColor(RSS_MUTED)
            .letterSpacing(1.2)
            .width('100%')
            .padding({ left: 14, top: 20, bottom: 6 })

          ForEach(groupFeedsByTag(this.feeds).filter((group: RssTagGroup) => group.tag.length > 0),
            (group: RssTagGroup) => {
              this.tagGroup(group)
            }, (group: RssTagGroup) => group.tag)

          Text('FEEDS')
            .fontSize(11)
            .fontColor(RSS_MUTED)
            .letterSpacing(1.2)
            .width('100%')
            .padding({ left: 14, top: 18, bottom: 6 })

          Column() {
            ForEach(groupFeedsByTag(this.feeds).filter((group: RssTagGroup) => group.tag.length === 0),
              (group: RssTagGroup) => {
                ForEach(group.feeds, (feed: RssFeed) => {
                  this.feedRow(feed, false)
                }, (feed: RssFeed) => feed.id)
              }, (group: RssTagGroup) => `untagged-${group.feeds.length}`)
          }
          .width('100%')
        }
        .width('100%')
        .padding({ left: 14, right: 14, bottom: 24 })
      }
      .layoutWeight(1)
      .scrollBar(BarState.Off)
    }
    .width('100%')
    .height('100%')
    .backgroundColor(RSS_BACKGROUND)
  }
}
