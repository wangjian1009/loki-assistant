/**
 * 健康模块共用按钮。
 *
 * 主按钮宽度随内容自适应，一屏至多一个；`text` 为无底文字按钮，
 * 用于行级操作（同步、绑定）与次级操作，不出现通栏大按钮。
 */
import { HEALTH_ACCENT, HEALTH_DISABLED, HEALTH_FILL, HEALTH_MUTED, HEALTH_SHADE } from './HealthTrend'
import { DETAIL, DETAIL_CONTROL_REGION } from './details/HealthDetailStyle'

@Component
export struct HealthButton {
  @Prop label: string = ''
  @Prop disabled: boolean = false
  @Prop active: boolean = true
  @Prop primary: boolean = false
  @Prop detail: boolean = false
  /** 无底文字按钮样式 */
  @Prop text: boolean = false
  action: () => void = () => {}

  private labelColor(): ResourceColor {
    if (this.text) { return this.disabled ? HEALTH_MUTED : HEALTH_ACCENT }
    if (this.disabled) { return HEALTH_DISABLED }
    if (this.primary || this.active) { return Color.White }
    return HEALTH_ACCENT
  }

  private buttonBackgroundColor(): ResourceColor {
    if (this.text) { return Color.Transparent }
    if (this.disabled) { return HEALTH_SHADE }
    if (this.primary || this.active) { return HEALTH_ACCENT }
    return HEALTH_FILL
  }

  build() {
    Button({ type: ButtonType.Normal }) {
      Text(this.label).fontSize(this.detail ? DETAIL.body : (this.primary ? 15 : 14)).fontWeight(FontWeight.Medium)
        .fontColor(this.labelColor())
    }.height(this.detail ? DETAIL.controlHeight : (this.text ? 32 : 44))
      .padding({ left: this.detail ? DETAIL.cardInset : (this.text ? 8 : (this.primary ? 20 : 14)),
        right: this.detail ? DETAIL.cardInset : (this.text ? 8 : (this.primary ? 20 : 14)) })
      .borderRadius(this.detail ? DETAIL.controlRadius : (this.text ? 8 : 12))
      .responseRegion(this.detail ? DETAIL_CONTROL_REGION : { width: '100%', height: '100%' })
      .backgroundColor(this.buttonBackgroundColor())
      .enabled(!this.disabled).accessibilityText(this.label).onClick(() => { this.action() })
  }
}
