// private 变体的设置页入口。public 变体由 src/public 下的同名文件替代，
// 两者由 entry/build-profile.json5 的 target sourceRoots 选择其一参与编译。
import { common } from '@kit.AbilityKit'
import { BODY_SIZE, BORDER, CONTENT_GAP, META_SIZE, PAGE_INSET, PRIMARY_TEXT, SECONDARY_TEXT,
  TOUCH_SIZE } from 'app_ui'

@Component
export struct VariantSettingsEntry {
  private async openDy(): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      await context.startAbility({ bundleName: context.abilityInfo.bundleName, abilityName: 'DyAbility' })
    } catch (_) {
      try { this.getUIContext().getPromptAction().showToast({ message: '无法打开 Dy，请重试' }) }
      catch (_) { console.error('无法显示 Dy 打开失败提示') }
    }
  }

  build() {
    Column() {
      Row({ space: CONTENT_GAP }) {
        SymbolGlyph($r('sys.symbol.picture')).fontSize(16).fontColor([SECONDARY_TEXT])
        Text('Dy').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).layoutWeight(1)
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(META_SIZE).fontColor([SECONDARY_TEXT])
      }.constraintSize({ minHeight: TOUCH_SIZE }).width('100%')
        .padding({ left: PAGE_INSET, right: PAGE_INSET, top: 6, bottom: 6 })
        .onClick(() => { this.openDy() }).accessibilityGroup(true).accessibilityText('打开 Dy')
      Divider().color(BORDER).strokeWidth(0.5)
    }.width('100%')
  }
}
