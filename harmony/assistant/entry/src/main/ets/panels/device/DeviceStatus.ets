import { CurrentDeviceState } from '../../app/CurrentDeviceState'
import { BODY_SIZE, BORDER, CONTENT_GAP, META_SIZE, PAGE_INSET, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT,
  SECTION_SIZE, SURFACE, TITLE_SIZE } from '../../components/AppPage'

@Component
export struct DeviceStatus {
  @ObjectLink device: CurrentDeviceState

  @Builder
  private summary() {
    Button({ type: ButtonType.Normal }) {
      Row({ space: CONTENT_GAP }) {
        Text(this.device.current?.name ?? '').fontSize(TITLE_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
        SymbolGlyph(this.device.detailsOpen ? $r('sys.symbol.chevron_up') : $r('sys.symbol.chevron_down'))
          .fontSize(META_SIZE).fontColor([SECONDARY_TEXT]).flexShrink(0).accessibilityLevel('no')
      }.width('100%')
    }.width('100%').constraintSize({ minHeight: 48 }).padding({ left: PAGE_INSET, right: PAGE_INSET })
      .borderRadius(PANEL_RADIUS).backgroundColor(Color.Transparent)
      .accessibilityText(this.device.current?.name ?? '')
      .accessibilityDescription(this.device.detailsOpen ? '收起设备详情' : '展开设备详情')
      .onClick(() => { this.device.detailsOpen = !this.device.detailsOpen })
  }

  @Builder
  private detailRow(label: string, value: () => string) {
    Row({ space: PAGE_INSET }) {
      Text(label).fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).layoutWeight(1)
      Text(value()).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).textAlign(TextAlign.End)
        .constraintSize({ maxWidth: '64%' })
    }.width('100%').constraintSize({ minHeight: 33 }).padding({ top: 6, bottom: 6 })
  }

  @Builder
  private details() {
    Column({ space: CONTENT_GAP }) {
      Divider().color(BORDER).strokeWidth(0.5)
      Column() {
        Text('设备信息').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
        this.detailRow('设备类型', () => this.device.current?.device_type === 'computer' ? '电脑' : '移动端')
        if (this.device.current?.bound_at != null) {
          Divider().color(BORDER).strokeWidth(0.5)
          this.detailRow('绑定时间', () => new Date((this.device.current?.bound_at ?? 0) * 1000).toLocaleString())
        }
        Divider().color(BORDER).strokeWidth(0.5)
        this.detailRow('设备标识', () => this.shortEndpointId())
      }.width('100%').alignItems(HorizontalAlign.Start)
    }.width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, bottom: PAGE_INSET })
  }

  private shortEndpointId(): string {
    const endpoint = this.device.current?.endpoint_id
    return endpoint ? `${endpoint.slice(0, 8)}…${endpoint.slice(-8)}` : ''
  }

  build() {
    Column() {
      if (this.device.current) {
        this.summary()
        if (this.device.detailsOpen) {
          this.details()
        }
      } else {
        Text('设备信息').width('100%').padding(PAGE_INSET)
          .fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
      }
    }.width('100%').backgroundColor(SURFACE).borderRadius(PANEL_RADIUS).border({ width: 0.5, color: BORDER })
  }
}
