import { ACCENT, BODY_SIZE, BORDER, CONTENT_GAP, META_SIZE, PAGE_INSET, PANEL_RADIUS, PRIMARY_TEXT,
  SECONDARY_TEXT, SECTION_SIZE, SURFACE, TOUCH_SIZE } from '../../components/AppPage'
import { SwipeMenu, SwipeMenuAction } from '../../components/SwipeMenu'
import { SlackPreview } from 'liblokiworkspace.so'
import { CurrentDeviceState } from '../../app/CurrentDeviceState'

@Component
export struct SlackCard {
  @ObjectLink @Watch('dashboardChanged') device: CurrentDeviceState
  @State private expanded: boolean = false
  @State private openedMenu: string = ''
  @State private markingRead: boolean = false
  private generation: number = -1

  aboutToAppear(): void { this.dashboardChanged() }

  private dashboardChanged(): void {
    const generation = this.device.dashboard?.generation ?? -1
    if (generation === this.generation) return
    this.generation = generation
    this.expanded = false
    this.openedMenu = ''
  }

  private canMarkRead(item: SlackPreview): boolean {
    return this.device.online && !this.device.slackStale && !!item.through_ts
  }

  private menuKey(item: SlackPreview): string {
    return `${item.id}:${item.through_ts}`
  }

  private actions(item: SlackPreview): SwipeMenuAction[] {
    if (!this.canMarkRead(item)) return []
    return [{ id: 'read', label: '标记为已读', icon: $r('sys.symbol.checkmark'),
      enabled: !this.markingRead, action: () => { this.markRead(item) } }]
  }

  private async markRead(item: SlackPreview): Promise<void> {
    if (this.markingRead || !this.canMarkRead(item)) return
    this.markingRead = true
    try {
      await this.device.markSlackRead(item)
      if (this.openedMenu === this.menuKey(item)) this.openedMenu = ''
    } catch (_) {
      try { this.getUIContext().getPromptAction().showToast({ message: '无法标记为已读，请重试' }) }
      catch (_) { console.error('无法标记 Slack 消息为已读') }
    } finally {
      this.markingRead = false
    }
  }

  @Builder
  private previewContent(item: SlackPreview) {
    Column({ space: 2 }) {
      Text(item.title).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).fontWeight(FontWeight.Medium)
        .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
      Text(`${item.team_name} · ${item.unread_count} 条未读`).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
      Text(item.preview).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
    }.width('100%').alignItems(HorizontalAlign.Start).backgroundColor(SURFACE)
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      Text('Slack 新消息').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
      if (this.device.slackPreviews.length > 0) {
        ForEach(this.device.slackPreviews.slice(0, this.expanded ? 20 : 2), (item: SlackPreview, index: number) => {
          if (index > 0) { Divider().color(BORDER).strokeWidth(0.5) }
          SwipeMenu({ itemId: this.menuKey(item), openedItem: $openedMenu, actions: this.actions(item),
            content: () => { this.previewContent(item) } })
        }, (item: SlackPreview, index: number) => `${index}:${JSON.stringify(item)}`)
        if (this.device.slackPreviews.length > 2) {
          Button(this.expanded ? '收起' : '查看更多 Slack 消息', { type: ButtonType.Normal })
            .constraintSize({ minHeight: TOUCH_SIZE }).padding({ left: 0, right: PAGE_INSET }).backgroundColor(Color.Transparent)
            .fontSize(BODY_SIZE).fontColor(ACCENT).onClick(() => { this.expanded = !this.expanded })
        }
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
      .grayscale(this.device.online && this.device.slackStale ? 1 : 0)
      .opacity(this.device.online && this.device.slackStale ? 0.65 : 1)
  }
}
