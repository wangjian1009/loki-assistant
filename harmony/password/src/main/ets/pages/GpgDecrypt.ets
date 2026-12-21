export interface GpgDecryptHost {
  cancel(): void
}

@Entry({ routeName: 'GpgDecrypt' })
@Component
struct GpgDecryptPage {
  private host?: GpgDecryptHost

  aboutToAppear(): void {
    this.host = this.getUIContext().getSharedLocalStorage()?.get<GpgDecryptHost>('gpgDecryptHost')
  }

  onBackPress(): boolean {
    if (!this.host) return false
    this.host.cancel()
    return true
  }

  build() {
    Column() {
      LoadingProgress().width(24).height(24).accessibilityText('正在处理解密请求')
    }.justifyContent(FlexAlign.Center).width('100%').height('100%').backgroundColor('#FFFFFF')
  }
}
