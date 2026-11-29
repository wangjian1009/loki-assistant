import { AlertLevel, AlertSummary } from 'liblokiworkspace.so'
import { CurrentDeviceState } from '../../app/CurrentDeviceState'
import { BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET, PANEL_RADIUS,
  PRIMARY_TEXT, SECONDARY_TEXT, SURFACE } from '../../components/AppPage'

function levelLabel(level: AlertLevel): string {
  switch (level) {
    case 'error': return '错误'
    case 'warning': return '警告'
    case 'info': return '信息'
  }
}

function alertDetails(alert: AlertSummary): string {
  const time = new Date(alert.updated_at * 1000).toLocaleString('zh-CN', { hour12: false })
  return alert.app ? `${alert.app} · ${time}` : time
}

@Component
export struct AlertPanel {
  @ObjectLink device: CurrentDeviceState

  build() {
    Column({ space: CONTENT_GAP }) {
      ForEach(this.device.alerts, (alert: AlertSummary, index: number) => {
        Column({ space: CONTENT_GAP }) {
          if (index > 0) {
            Divider().color(BORDER).strokeWidth(0.5)
          }
          Row({ space: CONTENT_GAP }) {
            Text(alert.title).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
              .layoutWeight(1)
            Text(levelLabel(alert.level)).fontSize(META_SIZE)
              .fontColor(alert.level === 'error' ? ERROR_TEXT : SECONDARY_TEXT)
          }.width('100%').alignItems(VerticalAlign.Top)
          if (alert.body) {
            Text(alert.body).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
          }
          Text(alertDetails(alert)).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
        }.width('100%').alignItems(HorizontalAlign.Start)
      }, (alert: AlertSummary, index: number) => `${index}:${JSON.stringify(alert)}`)
    }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
      .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
  }
}
