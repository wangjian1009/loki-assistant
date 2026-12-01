import { common } from '@kit.AbilityKit'
import { Application } from '../app/Application'
import { createCurrentDevicePanels } from '../app/BuiltInPanels'
import { CurrentDeviceState } from '../app/CurrentDeviceState'
import { NavigatorManager, NavigationResult, PageName } from '../app/NavigatorManager'
import { ACCENT, AppPage, BODY_SIZE, ComputerConnection, CONTENT_GAP, PANEL_RADIUS, TOUCH_SIZE,
  setSystemColors } from 'app_ui'
import { CurrentDeviceWidgets } from '../components/CurrentDeviceWidgets'
import { PopupMenu } from 'app_ui'
import { MailPanelState } from '../app/MailPanelState'
import { MailReader } from '../panels/mail/MailReader'

@Component
struct CurrentDevicePageContent {
  @ObjectLink mail: MailPanelState
  @BuilderParam home: () => void

  build() {
    Stack() {
      Column() {
        this.home()
      }.width('100%').height('100%').accessibilityLevel(this.mail.readerOpen ? 'no-hide-descendants' : 'auto')
      if (this.mail.readerOpen) {
        MailReader({ data: this.mail.reader, onRetry: () => { this.mail.loadReader() },
          readFile: (index: number) => this.mail.readFile(index), onClose: () => { this.mail.closeReader() } })
      }
    }.width('100%').height('100%')
  }
}

@Entry
@Component
struct Index {
  @StorageLink('lokiForeground') @Watch('onForegroundChanged') private foreground: boolean = true
  @State private device: CurrentDeviceState = new CurrentDeviceState()
  @State private editing: boolean = false
  private readonly panels = createCurrentDevicePanels()
  private visible: boolean = false

  private onForegroundChanged(): void {
    if (this.foreground && this.visible) {
      this.device.activate(AppStorage.get<Application>('lokiApplication'))
    } else {
      this.device.deactivate()
    }
  }

  onPageShow(): void {
    this.visible = true
    setSystemColors(this.getUIContext().getHostContext() as common.UIAbilityContext)
    this.onForegroundChanged()
  }

  onPageHide(): void {
    this.visible = false
    this.editing = false
    this.device.collapseDetails()
    this.device.mailPanel.closeReader()
    this.device.deactivate()
  }

  aboutToDisappear(): void {
    this.visible = false
    this.device.deactivate()
  }

  onBackPress(): boolean {
    if (this.device.mailPanel.readerOpen) {
      this.device.mailPanel.closeReader()
      return true
    }
    if (this.editing) {
      this.editing = false
      return true
    }
    if (this.device.collapseDetails()) { return true }
    const navigator = AppStorage.get<NavigatorManager>('lokiNavigator')
    if (!navigator || !navigator.canGoBack()) { return false }
    navigator.back()
    return true
  }

  private async openSection(page: PageName): Promise<void> {
    const result = await AppStorage.get<NavigatorManager>('lokiNavigator')?.openSection(page)
    if (result !== NavigationResult.Ok && result !== NavigationResult.Busy) {
      try { this.getUIContext().getPromptAction().showToast({ message: '无法打开页面，请重试' }) }
      catch (_) { console.error('无法显示页面打开失败提示') }
    }
  }

  @Builder
  private pageContent() {
    CurrentDeviceWidgets({ device: this.device, online: this.device.online, editing: $editing, registry: this.panels })
  }

  @Builder
  private moreIcon() {
    Row({ space: 3 }) {
      Circle().width(3).height(3).fill(ACCENT)
      Circle().width(3).height(3).fill(ACCENT)
      Circle().width(3).height(3).fill(ACCENT)
    }.accessibilityLevel('no')
  }

  @Builder
  private connectionAction() {
    ComputerConnection({ status: this.device.connectionStatus,
      detail: this.device.current?.detail ?? '',
      reconnecting: this.device.connectionStatus !== 'unavailable' && (this.device.current?.reconnecting ?? false),
      interactive: this.device.active,
      onReconnect: () => {
        AppStorage.get<Application>('lokiApplication')?.reconnect(this.device.current?.endpoint_id).catch((error: Error) => {
          console.error('无法重连当前电脑：' + error.message)
        })
      } })
  }

  @Builder
  private headerActions() {
    if (this.editing) {
      Button('完成', { type: ButtonType.Normal }).fontSize(BODY_SIZE).fontColor(ACCENT)
        .constraintSize({ minHeight: TOUCH_SIZE, minWidth: TOUCH_SIZE })
        .padding({ left: CONTENT_GAP, right: CONTENT_GAP })
        .backgroundColor(Color.Transparent).borderRadius(PANEL_RADIUS)
        .onClick(() => { this.editing = false })
    } else {
      PopupMenu({
        accessibilityLabel: '更多',
        items: [
          { id: 'devices', label: '设备管理', icon: $r('sys.symbol.computer'),
            action: () => { this.openSection(PageName.Devices) } },
          { id: 'settings', label: '设置', icon: $r('sys.symbol.gearshape'),
            action: () => { this.openSection(PageName.Settings) } }
        ],
        trigger: () => { this.moreIcon() }
      })
    }
  }

  @Builder
  private homePage() {
    AppPage({ title: $r('app.string.app_name'), compactHeader: true,
      titleLeading: () => { this.connectionAction() },
      actions: () => { this.headerActions() }, content: () => { this.pageContent() } })
  }

  build() {
    Stack() {
      CurrentDevicePageContent({ mail: this.device.mailPanel, home: () => { this.homePage() } })
    }.width('100%').height('100%')
  }
}
