// public 变体的设置页入口为空，「应用程序」区只显示版本行。
// 与 src/private/VariantSettingsEntry.ets 同名，由 target sourceRoots 选择其一参与编译。
@Component
export struct VariantSettingsEntry {
  build() {
    Column() {}
  }
}
