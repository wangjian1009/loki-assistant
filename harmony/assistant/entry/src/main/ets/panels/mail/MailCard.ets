import { ACCENT, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET,
  PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SECTION_SIZE, SELECTED_SURFACE, SURFACE,
  TOUCH_SIZE } from '../../components/AppPage'
import { MailActivity, MailStatus } from 'liblokiworkspace.so'
import { CurrentDeviceState } from '../../app/CurrentDeviceState'
import { mailSyncPhaseText } from './MailModel'

@Component
export struct MailCard {
  @ObjectLink @Watch('dashboardChanged') device: CurrentDeviceState
  @State private errorMessage: string = ''
  @State private expanded: boolean = false
  private generation: number = -1

  aboutToAppear(): void { this.dashboardChanged() }

  private get mail(): MailStatus | null {
    return this.device.dashboard?.mail ?? null
  }

  private get activity(): MailActivity | null {
    return this.device.dashboard?.mail_activity ?? null
  }

  private dashboardChanged(): void {
    const generation = this.device.dashboard?.generation ?? -1
    if (generation === this.generation) return
    this.generation = generation
    this.expanded = false
    this.errorMessage = ''
  }

  private async startSync(): Promise<void> {
    const workspace = this.device.workspace
    const endpoint = this.device.dashboard?.endpoint_id
    const generation = this.generation
    if (!this.device.online || !workspace || !endpoint || this.syncing()) return
    this.errorMessage = ''
    try {
      const native = await workspace.open()
      if (this.device.online && generation === this.generation) native.openMail().startSync(endpoint)
    } catch (error) {
      if (generation === this.generation) this.errorMessage = (error as Error).message
    }
  }

  private syncMessage(): string {
    if (this.errorMessage) { return this.errorMessage }
    if (this.activity?.error) { return this.activity.error.message }
    const phase = this.activity?.sync?.phase
    if (phase) { return mailSyncPhaseText(phase) ?? '' }
    return this.activity?.receiving ? '正在提交同步请求…' : ''
  }

  private syncing(): boolean {
    const phase = this.activity?.sync?.phase
    return !this.device.dashboard || !!this.activity?.receiving ||
      (!!phase && phase !== 'completed' && phase !== 'failed' && !this.activity?.error)
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      Row({ space: CONTENT_GAP }) {
        Column({ space: 2 }) {
          Text('邮件收件箱').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          if (typeof this.mail?.unread_count === 'number') {
            Text(`${this.mail.unread_count} 封未读`).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          }
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        Button({ type: ButtonType.Normal }) {
          Text('同步').fontSize(13).fontWeight(FontWeight.Medium).fontColor(ACCENT)
            .constraintSize({ minWidth: 56, minHeight: 30 }).padding({ left: CONTENT_GAP, right: CONTENT_GAP })
            .textAlign(TextAlign.Center).backgroundColor(SELECTED_SURFACE).borderRadius(7)
        }.constraintSize({ minHeight: TOUCH_SIZE }).padding(0).backgroundColor(Color.Transparent)
          .accessibilityText('同步邮件')
          .flexShrink(0).enabled(!this.syncing()).onClick(() => { this.startSync() })
      }.width('100%')
      if (this.syncMessage()) {
        Text(this.syncMessage()).fontSize(BODY_SIZE)
          .fontColor(this.errorMessage || this.activity?.error || this.activity?.sync?.phase === 'failed' ? ERROR_TEXT : SECONDARY_TEXT)
      }
      if (this.activity?.sync?.error) {
        Text(this.activity.sync.error).fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
      } else if (this.syncing() && this.activity?.sync?.messages?.length) {
        Text(this.activity.sync.messages[this.activity.sync.messages.length - 1])
          .fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
      }
      if (this.mail?.unread_subjects?.length) {
        ForEach(this.mail.unread_subjects.slice(0, this.expanded ? 20 : 2), (subject: string) => {
          Divider().color(BORDER).strokeWidth(0.5)
          Text(subject).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
        }, (subject: string, index: number) => `${index}:${subject}`)
        if (this.mail.unread_subjects.length > 2) {
          Button(this.expanded ? '收起' : '查看更多邮件', { type: ButtonType.Normal })
            .constraintSize({ minHeight: TOUCH_SIZE }).padding({ left: 0, right: PAGE_INSET }).backgroundColor(Color.Transparent)
            .fontSize(BODY_SIZE).fontColor(ACCENT).onClick(() => { this.expanded = !this.expanded })
        }
      } else if (this.mail?.unread_count == null) {
        Text('等待电脑更新邮件索引').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
      .grayscale(this.device.online ? 0 : 1).opacity(this.device.online ? 1 : 0.65).enabled(this.device.online)
  }
}
