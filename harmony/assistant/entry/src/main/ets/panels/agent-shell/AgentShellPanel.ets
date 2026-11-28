import { AgentShellSession } from 'liblokiworkspace.so'
import { common } from '@kit.AbilityKit'
import { AgentShellStatusIcon } from 'agent_viewer'
import { CurrentDeviceState } from '../../app/CurrentDeviceState'
import { deviceConnectionAppearance } from '../../components/DeviceConnection'
import { BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, PAGE_INSET, PANEL_RADIUS,
  PRIMARY_TEXT, SECONDARY_TEXT, SECTION_SIZE, SURFACE } from '../../components/AppPage'

@Component
export struct AgentShellPanel {
  @ObjectLink @Watch('dashboardChanged') device: CurrentDeviceState
  @State private errorMessage: string = ''
  private generation: number = -1

  aboutToAppear(): void { this.dashboardChanged() }

  private get sessions(): AgentShellSession[] | null {
    return this.device.dashboard?.agent_shell_sessions ?? null
  }

  private dashboardChanged(): void {
    const generation = this.device.dashboard?.generation ?? -1
    if (generation === this.generation) return
    this.generation = generation
    this.errorMessage = ''
  }

  private emptyMessage(): string {
    if (this.errorMessage) return this.errorMessage
    if (this.sessions) return '暂无会话'
    if (!this.device.current) return this.device.loaded ? '请选择一台电脑' : '正在读取设备状态'
    if (this.device.dashboard || this.device.online) return '尚未收到会话状态'
    return deviceConnectionAppearance(this.device.current.status).label
  }

  private openSession(id: string): void {
    if (!this.device.online) return
    const generation = this.generation
    this.errorMessage = ''
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    context.startAbility({ bundleName: context.abilityInfo.bundleName, moduleName: 'entry',
      abilityName: 'AgentViewerAbility', parameters: { sessionId: id } }).catch(() => {
      if (generation === this.generation) this.errorMessage = '无法打开 AI 远程对话'
    })
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      Text('Agent Shell').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
      if (this.sessions?.length) {
        ForEach(this.sessions, (session: AgentShellSession, index: number) => {
          Button({ type: ButtonType.Normal }) {
            Row({ space: CONTENT_GAP }) {
              Text(session.title || `会话 ${index + 1}`).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
                .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
              AgentShellStatusIcon({ phase: session.phase })
            }.width('100%')
          }.width('100%').constraintSize({ minHeight: 44 }).padding(0)
            .backgroundColor(Color.Transparent).onClick(() => { this.openSession(session.id) })
        }, (session: AgentShellSession, index: number) => JSON.stringify([session.id, session.phase, session.title, index]))
        if (this.errorMessage) {
          Text(this.errorMessage).fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
        }
      } else {
        Text(this.emptyMessage())
          .fontSize(BODY_SIZE).fontColor(this.errorMessage ? ERROR_TEXT : SECONDARY_TEXT)
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
      .grayscale(this.device.online ? 0 : 1).opacity(this.device.online ? 1 : 0.65).enabled(this.device.online)
  }
}
