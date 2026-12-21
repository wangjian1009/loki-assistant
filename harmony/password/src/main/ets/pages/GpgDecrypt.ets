export interface GpgDecryptHost {
  callerBundle: string
  confirm(): Promise<void>
  cancel(): void
}

@Entry({ routeName: 'GpgDecrypt' })
@Component
struct GpgDecryptPage {
  @State private busy: boolean = false
  private host?: GpgDecryptHost

  aboutToAppear(): void {
    this.host = this.getUIContext().getSharedLocalStorage()?.get<GpgDecryptHost>('gpgDecryptHost')
  }

  onBackPress(): boolean {
    if (!this.busy) this.host?.cancel()
    return true
  }

  private async confirm(): Promise<void> {
    if (this.busy || !this.host) return
    this.busy = true
    try {
      await this.host.confirm()
    } finally {
      this.busy = false
    }
  }

  build() {
    Column({ space: 16 }) {
      Text('解密文件').fontSize(28).fontWeight(FontWeight.Medium).width('100%')
      Text(this.host?.callerBundle ?? '').fontSize(14).fontColor('#5D616A').width('100%').copyOption(CopyOptions.None)
      Text('解密后，文件内容将交给此应用。').fontSize(16).width('100%')
      if (this.busy) {
        LoadingProgress().width(24).height(24).accessibilityText('正在处理解密请求')
      } else {
        Row({ space: 12 }) {
          Button('取消').type(ButtonType.Capsule).backgroundColor('#ECEFF3').fontColor('#242832')
            .layoutWeight(1).onClick(() => this.host?.cancel())
          Button('使用指纹解密').type(ButtonType.Capsule)
            .layoutWeight(1).onClick(() => { void this.confirm() })
        }.width('100%')
      }
    }.justifyContent(FlexAlign.Center).alignItems(HorizontalAlign.Start)
      .padding(32).width('100%').height('100%').backgroundColor('#FFFFFF')
  }
}
