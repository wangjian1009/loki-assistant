import { common } from '@kit.AbilityKit'
import { DeviceRecord, Health as NativeHealth, Metric, MetricRecord, MetricTrend } from 'liblokiworkspace.so'
import { HealthPage, HealthScreen } from '../HealthScreen'
import { DeviceRunner } from '../importers/device/DeviceRunner'
import { HuaweiSteps } from '../importers/huawei/HuaweiSteps'

export interface HealthHost {
  openHealth(): Promise<NativeHealth>
}

@Entry({ routeName: 'Health' })
@Component
struct Health {
  /** 每指标最新一条记录，首页行列表数据源 */
  @State private records: MetricRecord[] = []
  /** 各指标固定算法的趋势判定 */
  @State private trends: MetricTrend[] = []
  /** 全量步数记录，步数详情与对照页数据源 */
  @State private stepRecords: MetricRecord[] = []
  /** 已绑定测量设备，首页设备条数据源 */
  @State private devices: DeviceRecord[] = []
  @State private importing: boolean = false
  @State private notice: string = ''
  @State private historyError: string = ''
  @State private loading: boolean = true
  @State private page: HealthPage = HealthPage.Overview
  private historyRequest: number = 0
  /** 页面级同步控制器：首页设备区与设备页共用，切页不中断同步 */
  private runner: DeviceRunner = new DeviceRunner({
    openHealth: () => this.module(),
    context: () => this.context(),
    onDeviceChange: () => { this.refresh() }
  })

  onPageShow(): void {
    this.refresh()
  }

  aboutToDisappear(): void {
    this.runner.dispose()
  }

  onBackPress(): boolean {
    if (this.page === HealthPage.Overview) { return false }
    this.page = HealthPage.Overview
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
      const health = await this.module()
      const records = await health.query({ perMetricLimit: 1 })
      const trends = await health.trends()
      const stepRecords = await health.query({ metric: Metric.Steps })
      const devices = await health.devices()
      if (request === this.historyRequest) {
        this.records = records
        this.trends = trends
        this.stepRecords = stepRecords
        this.devices = devices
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
        trends: this.trends,
        stepRecords: this.stepRecords,
        devices: this.devices,
        importing: this.importing,
        notice: this.notice,
        historyError: this.historyError,
        loading: this.loading,
        page: this.page,
        runner: this.runner,
        onNavigate: (page: HealthPage) => { this.page = page },
        onBack: () => { this.onBackPress() },
        onImport: () => { this.importSteps() },
        onRetry: () => { this.refresh() }
      })
    }.width('100%').height('100%')
  }
}
