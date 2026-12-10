@Component
export struct WorkoutIcon {
  @Prop activity: string = ''
  @Prop diameter: number = 44

  private symbol(): Resource {
    if (this.activity === '泳池游泳') { return $r('sys.symbol.figure_pool_swim') }
    if (this.activity === '户外跑步') { return $r('sys.symbol.figure_run') }
    if (this.activity === '自由训练') { return $r('sys.symbol.free_training') }
    if (this.activity === '室内步行' || this.activity === '户外步行') { return $r('sys.symbol.figure_walk') }
    return $r('sys.symbol.sport')
  }

  private color(): ResourceColor {
    if (this.activity === '泳池游泳') { return '#2169E8' }
    if (this.activity === '户外跑步') { return '#C65816' }
    if (this.activity === '自由训练') { return '#338547' }
    if (this.activity === '室内步行' || this.activity === '户外步行') { return '#137F80' }
    return '#626D82'
  }

  build() {
    Stack() {
      SymbolGlyph(this.symbol()).fontSize(this.diameter * 0.57).fontColor([Color.White]).accessibilityLevel('no')
    }.width(this.diameter).height(this.diameter).borderRadius(this.diameter / 2).backgroundColor(this.color())
      .accessibilityLevel('no')
  }
}
