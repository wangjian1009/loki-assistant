import { ACCENT, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET,
  PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SECTION_SIZE, SELECTED_SURFACE, SURFACE,
  TOUCH_SIZE } from '../../components/AppPage'
import { MailPanelState } from '../../app/MailPanelState'

@Component
export struct MailCard {
  @ObjectLink panel: MailPanelState

  build() {
    Column({ space: CONTENT_GAP }) {
      Row({ space: CONTENT_GAP }) {
        Column({ space: 2 }) {
          Text('邮件收件箱').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          if (this.panel.data.unreadCount !== null) {
            Text(`${this.panel.data.unreadCount} 封未读`).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          }
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        Button({ type: ButtonType.Normal }) {
          Text(this.panel.data.syncing ? '同步中…' : '同步').fontSize(13).fontWeight(FontWeight.Medium).fontColor(ACCENT)
            .constraintSize({ minWidth: 56, minHeight: 30 }).padding({ left: CONTENT_GAP, right: CONTENT_GAP })
            .textAlign(TextAlign.Center).backgroundColor(SELECTED_SURFACE).borderRadius(7)
        }.constraintSize({ minHeight: TOUCH_SIZE }).padding(0).backgroundColor(Color.Transparent)
          .accessibilityText(this.panel.data.syncing ? '正在同步邮件' : '同步邮件')
          .flexShrink(0).enabled(this.panel.data.canSync).onClick(() => { this.panel.startSync() })
      }.width('100%')
      if (this.panel.data.feedback) {
        Text(this.panel.data.feedback).fontSize(META_SIZE).width('100%')
          .fontColor(this.panel.data.failed ? ERROR_TEXT : SECONDARY_TEXT)
      }
      if (this.panel.data.progressDetail) {
        Text(this.panel.data.progressDetail).fontSize(META_SIZE).width('100%').fontColor(SECONDARY_TEXT)
          .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
      }
      if (this.panel.data.subjects.length > 0) {
        ForEach(this.panel.data.subjects.slice(0, this.panel.data.expanded ? 20 : 2), (subject: string) => {
          Divider().color(BORDER).strokeWidth(0.5)
          Text(subject).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
        }, (subject: string, index: number) => `${index}:${subject}`)
        if (this.panel.data.subjects.length > 2) {
          Button(this.panel.data.expanded ? '收起' : '查看更多邮件', { type: ButtonType.Normal })
            .constraintSize({ minHeight: TOUCH_SIZE }).padding({ left: 0, right: PAGE_INSET }).backgroundColor(Color.Transparent)
            .fontSize(BODY_SIZE).fontColor(ACCENT).onClick(() => { this.panel.toggleExpanded() })
        }
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
  }
}
