import { ACCENT, BODY_SIZE, BORDER, CONTENT_GAP, META_SIZE, PAGE_INSET, PANEL_RADIUS, PRIMARY_TEXT,
  SECONDARY_TEXT, SECTION_SIZE, SURFACE, TOUCH_SIZE } from '../../components/AppPage'
import { SlackPreview, SlackStatus } from 'liblokiworkspace.so'
import { CurrentDeviceState } from '../../app/CurrentDeviceState'

@Component
export struct SlackCard {
  @ObjectLink @Watch('dashboardChanged') device: CurrentDeviceState
  @State private expanded: boolean = false
  private generation: number = -1

  aboutToAppear(): void { this.dashboardChanged() }

  private get slack(): SlackStatus | null {
    return this.device.dashboard?.slack ?? null
  }

  private dashboardChanged(): void {
    const generation = this.device.dashboard?.generation ?? -1
    if (generation === this.generation) return
    this.generation = generation
    this.expanded = false
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      Text('Slack 新消息').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
      if (this.slack?.unread_previews?.length) {
        ForEach(this.slack.unread_previews.slice(0, this.expanded ? 20 : 2), (item: SlackPreview, index: number) => {
          if (index > 0) { Divider().color(BORDER).strokeWidth(0.5) }
          Column({ space: 2 }) {
            Text(item.title).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).fontWeight(FontWeight.Medium)
              .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
            Text(`${item.team_name} · ${item.unread_count} 条未读`).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
            Text(item.preview).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
          }.width('100%').alignItems(HorizontalAlign.Start)
        }, (item: SlackPreview) => `${item.id}:${item.unread_count}:${item.preview}`)
        if (this.slack.unread_previews.length > 2) {
          Button(this.expanded ? '收起' : '查看更多 Slack 消息', { type: ButtonType.Normal })
            .constraintSize({ minHeight: TOUCH_SIZE }).padding({ left: 0, right: PAGE_INSET }).backgroundColor(Color.Transparent)
            .fontSize(BODY_SIZE).fontColor(ACCENT).onClick(() => { this.expanded = !this.expanded })
        }
      } else {
        Text(this.slack ? '暂无未读消息' : '尚未收到 Slack 状态').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
      .grayscale(this.device.online ? 0 : 1).opacity(this.device.online ? 1 : 0.65).enabled(this.device.online)
  }
}
