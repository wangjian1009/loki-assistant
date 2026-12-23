/** 未读和全部文章共用列表，按日期分组。 */
import { RssRow } from 'liblokiworkspace.so'
import { RssToolButton } from './RssToolButton'
import { fileUri } from '@kit.CoreFileKit'
import { formatTime, listItems, RssListItem } from './RssModel'
import {
  RSS_BACKGROUND, RSS_FAINT, RSS_MUTED, RSS_PLACEHOLDER, RSS_SELECTED, RSS_TEXT
} from './RssTheme'

type ImageSource = (id: string, icon: boolean) => Promise<string>

@Component
struct RssImage {
  @Require @Prop entryId: string
  @Prop icon: boolean = false
  @Prop name: string = ''
  onImage: ImageSource = async () => ''
  @State private path: string = ''

  aboutToAppear(): void {
    this.onImage(this.entryId, this.icon).then(path => {
      this.path = path
    }).catch(() => { this.path = '' })
  }

  build() {
    Stack() {
      if (this.path) {
        Image(fileUri.getUriFromPath(this.path)).width('100%').height('100%')
          .objectFit(this.icon ? ImageFit.Contain : ImageFit.Cover)
          .onError(() => { this.path = '' })
      } else if (this.icon) {
        Text(Array.from(this.name.trim())[0]?.toUpperCase() ?? '•')
          .fontSize(13).fontWeight(FontWeight.Medium).fontColor(RSS_MUTED)
          .maxLines(1)
      }
    }
    .width(this.icon ? 22 : 66).height(this.icon ? 22 : 66).borderRadius(5).clip(true)
    .backgroundColor(this.icon ? (this.path ? Color.Transparent : RSS_SELECTED) : RSS_PLACEHOLDER)
    .accessibilityLevel('no')
  }
}

@Component
export struct RssEntriesScreen {
  @Prop unreadCount: number | undefined = undefined
  @Prop entries: RssRow[] = []
  @Prop hasMore: boolean = false
  @Prop updating: boolean = false
  @Prop pendingFeeds: number = 0
  @Prop query: string = ''
  @Prop unreadOnly: boolean = true
  onMarkAllRead: () => void = () => {}
  onSearch: (query: string) => void = () => {}
  onToggleUnread: () => void = () => {}
  onOpen: (id: string) => void = () => {}
  onImage: ImageSource = async () => ''
  onReachEnd: () => void = () => {}
  onRefresh: () => void = () => {}
  @State private showSearch: boolean = false
  @State private searchText: string = ''

  aboutToAppear(): void {
    this.searchText = this.query
    this.showSearch = this.query.length > 0
  }

  private closeSearch(): void {
    this.showSearch = false
    this.searchText = ''
    if (this.query) {
      this.onSearch('')
    }
  }

  @Builder
  private dayHeader(label: string) {
    Text(label)
      .fontSize(12)
      .fontWeight(FontWeight.Medium)
      .fontColor(RSS_MUTED)
      .width('100%')
      .padding({ left: 48, top: 16, bottom: 4 })
  }

  @Builder
  private entryRow(entry: RssRow) {
    Row() {
      RssImage({ entryId: entry.id, icon: true, name: entry.feed_title, onImage: this.onImage })
        .margin({ right: 8, top: 18 })

      Column() {
        Row() {
          if (!this.unreadOnly && entry.unread) {
            Circle({ width: 6, height: 6 }).fill(RSS_TEXT).margin({ right: 5 })
          }
          Text(entry.feed_title.toUpperCase())
            .fontSize(11)
            .fontWeight(FontWeight.Medium)
            .fontColor(RSS_FAINT)
            .letterSpacing(0.4)
            .layoutWeight(1)
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
          Text(formatTime(entry.date))
            .fontSize(11)
            .fontColor(RSS_FAINT)
        }
        .width('100%')

        Text(entry.title)
          .fontSize(16)
          .fontWeight(entry.unread ? FontWeight.Medium : FontWeight.Regular)
          .fontColor(entry.unread ? RSS_TEXT : RSS_MUTED)
          .lineHeight(22)
          .maxLines(3)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
          .width('100%')
          .margin({ top: 2 })

        if (entry.summary) {
          Text(entry.summary)
            .fontSize(14)
            .fontColor(RSS_FAINT)
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
            .width('100%')
            .margin({ top: 2 })
        }
      }
      .layoutWeight(1)
      .alignItems(HorizontalAlign.Start)

      if (entry.has_thumbnail) {
        RssImage({ entryId: entry.id, onImage: this.onImage })
          .margin({ left: 10, top: 16 })
      }
    }
    .width('100%')
    .alignItems(VerticalAlign.Top)
    .padding({ left: 18, right: 18, top: 10, bottom: 10 })
    .onClick(() => this.onOpen(entry.id))
  }

  build() {
    Column() {
      Row() {
        Column({ space: 2 }) {
          Text(this.unreadOnly ? '未读' : '全部文章')
            .fontSize(23).fontWeight(FontWeight.Bold).fontColor(RSS_TEXT)
          if (this.unreadCount !== undefined) {
            Text(`${this.unreadCount} 篇未读`).fontSize(12).fontColor(RSS_FAINT)
          }
        }
        .alignItems(HorizontalAlign.Start)
        .layoutWeight(1)
        RssToolButton({ icon: $r('sys.symbol.arrow_clockwise'), label: '刷新订阅',
          action: () => this.onRefresh() })
      }
      .width('100%')
      .padding({ left: 48, right: 10, top: 14, bottom: 4 })

      if (this.showSearch) {
        Row() {
          TextInput({ text: this.searchText, placeholder: '搜索标题' })
            .layoutWeight(1)
            .height(38)
            .backgroundColor(RSS_PLACEHOLDER)
            .borderRadius(10)
            .onChange((value: string) => {
              this.searchText = value
            })
            .onSubmit(() => {
              this.onSearch(this.searchText.trim())
            })
          Text('取消')
            .fontSize(13)
            .fontColor(RSS_MUTED)
            .margin({ left: 12 })
            .onClick(() => this.closeSearch())
        }
        .width('100%')
        .padding({ left: 18, right: 18, top: 8 })
      }

      if (this.updating) {
        Row() {
          Circle({ width: 6, height: 6 }).fill(RSS_MUTED)
          Text(`更新中 · 剩余 ${this.pendingFeeds} 个订阅`)
            .fontSize(11)
            .fontColor(RSS_MUTED)
            .margin({ left: 8 })
        }
        .width('100%')
        .padding({ left: 48, top: 6 })
      }

      List() {
        ForEach(listItems(this.entries), (item: RssListItem) => {
          ListItem() {
            Column() {
              if (item.dayHeader) {
                this.dayHeader(item.dayHeader)
              }
              this.entryRow(item.entry)
            }
          }
        }, (item: RssListItem) => `${item.dayHeader}|${item.entry.unread}|${item.entry.id}`)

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
      .onReachEnd(() => this.onReachEnd())

      Row() {
        RssToolButton({ icon: $r('sys.symbol.checkmark_circle'), label: '全部标为已读',
          action: () => this.onMarkAllRead() })
        Row({ space: 7 }) {
          Circle({ width: 7, height: 7 }).fill(this.unreadOnly ? RSS_TEXT : Color.Transparent)
            .stroke(RSS_MUTED).strokeWidth(1)
          Text(this.unreadOnly ? '只看未读' : '全部文章')
            .fontSize(12).fontWeight(FontWeight.Medium).fontColor(RSS_TEXT)
        }
        .padding({ left: 16, right: 16, top: 8, bottom: 8 })
        .borderRadius(18)
        .backgroundColor(RSS_SELECTED)
        .accessibilityText(this.unreadOnly ? '当前只看未读，切换至全部文章' : '当前显示全部文章，切换至只看未读')
        .onClick(() => this.onToggleUnread())
        RssToolButton({ icon: $r('sys.symbol.magnifyingglass'), label: this.showSearch ? '关闭搜索' : '搜索标题',
          tint: this.showSearch ? RSS_TEXT : RSS_MUTED,
          action: () => {
            if (this.showSearch) {
              this.closeSearch()
            } else {
              this.showSearch = true
            }
          } })
      }
      .width('100%').height(54).padding({ left: 10, right: 10 })
      .justifyContent(FlexAlign.SpaceBetween)
    }
    .width('100%')
    .height('100%')
    .backgroundColor(RSS_BACKGROUND)
  }
}
