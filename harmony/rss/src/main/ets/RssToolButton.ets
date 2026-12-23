import { RSS_MUTED } from './RssTheme'

@Component
export struct RssToolButton {
  @Require @Prop icon: Resource
  @Require @Prop label: string
  @Prop iconSize: number = 20
  @Prop tint: string = RSS_MUTED
  action: () => void = () => {}

  build() {
    Button({ type: ButtonType.Circle }) {
      SymbolGlyph(this.icon).fontSize(this.iconSize).fontColor([this.tint])
    }
    .width(44).height(44)
    .backgroundColor(Color.Transparent)
    .accessibilityText(this.label)
    .onClick(() => this.action())
  }
}
