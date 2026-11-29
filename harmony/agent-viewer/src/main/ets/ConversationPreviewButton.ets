@Component
export struct ConversationPreviewButton {
  @Prop label: string = ''
  @Prop available: boolean = true
  onPress: () => void = () => {}

  build() {
    Button({ type: ButtonType.Normal }) {
      Row() {
        Text(this.label).fontSize(12).fontColor('#C2CCFF').maxLines(1)
      }.height(20).constraintSize({ minWidth: 44 }).padding({ left: 8, right: 8 })
        .justifyContent(FlexAlign.Center).backgroundColor('#1B1F28').borderRadius(6)
    }.height(44).padding(0).backgroundColor(Color.Transparent).borderRadius(6).flexShrink(0)
      .accessibilityText(this.label).enabled(this.available).onClick(() => { this.onPress() })
  }
}
