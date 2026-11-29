import { AgentShellSession } from 'liblokiworkspace.so'
import { common } from '@kit.AbilityKit'
import { AgentShellStatusIcon } from 'agent_viewer'
import { CurrentDeviceState } from '../../app/CurrentDeviceState'
import { BODY_SIZE, BORDER, CONTENT_GAP, PAGE_INSET, PANEL_RADIUS,
  PRIMARY_TEXT, SECTION_SIZE, SURFACE } from '../../components/AppPage'

@Component
export struct AgentShellPanel {
  @ObjectLink device: CurrentDeviceState

  private async openSession(id: string): Promise<void> {
    if (!this.device.online || this.device.agentShellStale) return
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      await context.startAbility({ bundleName: context.abilityInfo.bundleName, moduleName: 'entry',
        abilityName: 'AgentViewerAbility', parameters: { sessionId: id } })
    } catch (_) {
      console.error('无法打开 AI 远程对话')
    }
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      Text('Agent Shell').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
      if (this.device.agentShellSessions.length) {
        ForEach(this.device.agentShellSessions, (session: AgentShellSession, index: number) => {
          Button({ type: ButtonType.Normal }) {
            Row({ space: CONTENT_GAP }) {
              Text(session.title || `会话 ${index + 1}`).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
                .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
              AgentShellStatusIcon({ phase: session.phase })
            }.width('100%')
          }.width('100%').constraintSize({ minHeight: 44 }).padding(0)
            .backgroundColor(Color.Transparent).enabled(this.device.online && !this.device.agentShellStale)
            .onClick(() => { this.openSession(session.id) })
        }, (session: AgentShellSession, index: number) => JSON.stringify([session.id, session.phase, session.title, index]))
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
      .grayscale(this.device.online && this.device.agentShellStale ? 1 : 0)
      .opacity(this.device.online && this.device.agentShellStale ? 0.65 : 1)
  }
}
