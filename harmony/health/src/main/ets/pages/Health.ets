import { common } from '@kit.AbilityKit'
import { Health as NativeHealth } from 'liblokiworkspace.so'
import { HealthPage, HealthScreen } from '../HealthScreen'
import { StepRecord } from '../HealthSteps'
import { HuaweiSteps } from '../importers/huawei/HuaweiSteps'

export interface HealthHost {
  openHealth(): Promise<NativeHealth>
}

@Entry({ routeName: 'Health' })
@Component
struct Health {
  @State private records: StepRecord[] = []
  @State private pending: number = 0
  @State private importing: boolean = false
  @State private notice: string = ''
  @State private historyError: string = ''
  @State private loading: boolean = true
  @State private page: HealthPage = HealthPage.Overview
  private historyRequest: number = 0

  onPageShow(): void {
    this.refresh()
  }

  onBackPress(): boolean {
    if (this.page === HealthPage.Overview) { return false }
    if (this.page === HealthPage.Authorization || this.page === HealthPage.Devices) {
      this.page = HealthPage.Sources
    } else {
      this.page = HealthPage.Overview
    }
    return true
  }

  private context(): common.UIAbilityContext {
    return this.getUIContext().getHostContext() as common.UIAbilityContext
  }

  private async module(): Promise<NativeHealth> {
    const host = this.getUIContext().getSharedLocalStorage()?.get<HealthHost>('healthHost')
    if (!host) throw new Error('无法连接健康数据')
    return host.openHealth()
  }

  private async refresh(): Promise<void> {
    const request = ++this.historyRequest
    this.loading = true
    this.historyError = ''
    try {
      const history = await (await this.module()).stepHistory()
      if (request === this.historyRequest) {
        this.records = history.records
        this.pending = history.pending
      }
    } catch (_) {
      if (request === this.historyRequest) { this.historyError = '无法读取本机健康记录' }
    } finally {
      if (request === this.historyRequest) { this.loading = false }
    }
  }

  private async importSteps(): Promise<void> {
    if (this.importing) { return }
    this.importing = true
    this.notice = ''
    try {
      const health = await this.module()
      const importer = new HuaweiSteps(this.context(), (openId, totals) => health.write(openId, totals))
      const changed = await importer.importSteps()
      this.notice = changed === 0 ? '暂无新增或更新的步数。' : '已保存 ' + changed.toString() + ' 天的步数。'
    } catch (error) {
      this.notice = (error as Error).message || '导入步数失败，请重试。'
    } finally {
      await this.refresh()
      this.importing = false
    }
  }

  build() {
    Column() {
      HealthScreen({
        records: this.records,
        pending: this.pending,
        importing: this.importing,
        notice: this.notice,
        historyError: this.historyError,
        loading: this.loading,
        page: this.page,
        onNavigate: (page: HealthPage) => { this.page = page },
        onBack: () => { this.onBackPress() },
        onImport: () => { this.importSteps() },
        onRetry: () => { this.refresh() },
        openHealth: () => this.module()
      })
    }.width('100%').height('100%')
  }
}
