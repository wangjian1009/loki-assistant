import { common } from '@kit.AbilityKit'
import { ConfigField, DeviceRecord, DiarySyncProgress, Health as NativeHealth, MedicationConfigRecord, MedicationDay, MedicationGroup, MedicationItem, MedicationPlan, MedicationRecord, Metric, ScheduledMedication, MetricRecord,
  MetricTrend, WorkoutRecord } from 'liblokiworkspace.so'
import { HealthPage, HealthScreen } from '../HealthScreen'
import { DIARY_SYNC_PANEL_HEIGHT, DiarySyncPanelState } from '../DiarySyncPanel'
import { DeviceRunner } from '../importers/device/DeviceRunner'
import { HuaweiSteps } from '../importers/huawei/HuaweiSteps'
import { localDate, todayString } from '../HealthDateRange'

export interface HealthHost {
  openHealth(): Promise<NativeHealth>
}

interface PendingMedication {
  date: string
  plan: MedicationPlan
}

function sameMedication(first: MedicationPlan, second: MedicationPlan): boolean {
  return first.time === second.time && first.name === second.name
}

function markMedicationTaken(day: MedicationDay, plans: MedicationPlan[]): MedicationDay {
  const groups = day.groups.map((group: MedicationGroup): MedicationGroup => {
    const items = group.items.map((item: MedicationItem): MedicationItem => {
      return !item.taken && plans.some(plan => sameMedication(plan, item.plan)) ?
        { plan: item.plan, taken: true } : item
    })
    return { time: group.time, items, pending: items.filter(item => !item.taken).length }
  })
  return { date: day.date, groups }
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
  @State private workouts: WorkoutRecord[] = []
  @State private schedule: ScheduledMedication[] = []
  @State private configRecords: MedicationConfigRecord[] = []
  @State private emptyConfigRecord: MedicationConfigRecord | null = null
  @State private medicationDay: MedicationDay | null = null
  @State private pendingMedications: PendingMedication[] = []
  @State private medicationPlans: MedicationPlan[] = []
  @State private medicationRecords: MedicationRecord[] = []
  @State private medicationError: string = ''
  /** 详情默认插件的选中指标 */
  @State private detailMetric: Metric = Metric.UricAcid
  /** 选中指标的全量记录，详情默认插件数据源 */
  @State private detailRecords: MetricRecord[] = []
  /** 已绑定测量设备，首页设备条数据源 */
  @State private devices: DeviceRecord[] = []
  @State private importing: boolean = false
  @State private syncingDiary: boolean = false
  @State private diaryPanel: DiarySyncPanelState = {}
  @State private diaryPanelHeight: number = 0
  @State private notice: string = ''
  @State private historyError: string = ''
  @State private loading: boolean = true
  @State private page: HealthPage = HealthPage.Overview
  @State private today: string = todayString()
  private historyRequest: number = 0
  private medicationRequest: number = 0
  private medicationSaveVersion: number = 0
  private medicationRecordsRequest: number = 0
  private midnightTimer: number = -1
  private diaryPanelTimer: number = -1
  private diarySyncRun: number = 0
  /** 页面级同步控制器：首页设备区与设备页共用，切页不中断同步 */
  private runner: DeviceRunner = new DeviceRunner({
    openHealth: () => this.module(),
    context: () => this.context(),
    onDeviceChange: () => { this.refresh() }
  })

  onPageShow(): void {
    this.refreshToday()
    this.refresh()
    this.refreshMedication()
  }

  onPageHide(): void {
    clearTimeout(this.midnightTimer)
  }

  private refreshToday(): void {
    clearTimeout(this.midnightTimer)
    const now = new Date()
    this.today = localDate(now)
    const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1)
    this.midnightTimer = setTimeout(() => {
      this.refreshToday()
      this.refreshMedication()
    }, tomorrow.getTime() - now.getTime())
  }

  aboutToDisappear(): void {
    clearTimeout(this.midnightTimer)
    this.runner.dispose()
    this.medicationRequest++
    this.medicationRecordsRequest++
    this.diarySyncRun++
    clearTimeout(this.diaryPanelTimer)
    this.diaryPanelTimer = -1
    this.syncingDiary = false
    this.diaryPanelHeight = 0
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
    // 处于详情页时同步刷新其全量记录，设备同步完成后详情随之更新
    const detail = this.page === HealthPage.Metric ? this.detailMetric : undefined
    try {
      const health = await this.module()
      const records = await health.query({ perMetricLimit: 1 })
      const trends = await health.trends()
      const stepRecords = await health.query({ metric: Metric.Steps })
      const workouts = await health.workouts()
      const detailRecords = detail === undefined ? [] : await health.query({ metric: detail })
      const devices = await health.devices()
      if (request === this.historyRequest) {
        this.records = records
        this.trends = trends
        this.stepRecords = stepRecords
        this.workouts = workouts
        if (detail !== undefined) { this.detailRecords = detailRecords }
        this.devices = devices
      }
    } catch (_) {
      if (request === this.historyRequest) { this.historyError = '无法读取本机健康记录' }
    } finally {
      if (request === this.historyRequest) { this.loading = false }
    }
  }

  private async refreshMedication(): Promise<void> {
    const request = ++this.medicationRequest
    const recordsRequest = ++this.medicationRecordsRequest
    try {
      const health = await this.module()
      const saveVersion = this.medicationSaveVersion
      const day = await health.medicationDay()
      const plans = await health.medicationPlans()
      const records = await health.medicationRecords()
      const schedule = await health.scheduledMedications()
      const configRecords = await health.medicationConfiguration()
      if (request === this.medicationRequest) {
        this.schedule = schedule
        this.configRecords = configRecords
        this.emptyConfigRecord = health.newMedicationConfiguration()
        if (saveVersion !== this.medicationSaveVersion && this.medicationDay?.date === day.date) {
          // 此次查询可能早于勾选保存，只把同日已确认的药品并入结果。
          const taken = this.medicationDay.groups.flatMap(group => group.items)
            .filter(item => item.taken).map(item => item.plan)
          this.medicationDay = markMedicationTaken(day, taken)
        } else {
          this.medicationDay = day
        }
        this.medicationPlans = plans
        if (recordsRequest === this.medicationRecordsRequest) { this.medicationRecords = records }
        this.medicationError = ''
      }
    } catch (_) {
      if (request === this.medicationRequest) { this.medicationError = '无法读取本机用药数据' }
    }
  }

  private async refreshMedicationRecords(health: NativeHealth): Promise<void> {
    const request = ++this.medicationRecordsRequest
    try {
      const records = await health.medicationRecords()
      if (request === this.medicationRecordsRequest) { this.medicationRecords = records }
    } catch (_) {}
  }

  private async registerPillbox(serial: string): Promise<void> {
    const health = await this.module()
    await health.registerPillbox(serial)
    this.devices = await health.devices()
  }

  private async saveMedicationPlan(plan: MedicationPlan): Promise<void> {
    const health = await this.module()
    await health.saveMedicationPlan(plan)
    await this.refreshMedication()
  }

  private async clearMedicationPlan(device: string, compartment: number): Promise<void> {
    const health = await this.module()
    await health.clearMedicationPlan(device, compartment)
    await this.refreshMedication()
  }

  private async saveConfiguration(original: MedicationConfigRecord[],
    records: MedicationConfigRecord[]): Promise<void> {
    const health = await this.module()
    // 原生绑定需要普通数组，表单状态中的数组由 ArkUI 代理。
    const payload = (entries: MedicationConfigRecord[]): MedicationConfigRecord[] =>
      Array.from(entries, (entry: MedicationConfigRecord): MedicationConfigRecord => ({
        name: entry.name, fields: Array.from(entry.fields, (field: ConfigField): ConfigField => ({
          key: field.key, label: field.label, kind: field.kind, value: field.value,
          choices: Array.from(field.choices), selected: Array.from(field.selected)
        }))
      }))
    await health.saveMedicationConfiguration(payload(original), payload(records))
    await this.refreshMedication()
  }

  private displayedMedicationDay(): MedicationDay | null {
    const day = this.medicationDay
    if (day === null || this.pendingMedications.length === 0) { return day }
    const plans = this.pendingMedications.filter(entry => entry.date === day.date).map(entry => entry.plan)
    return markMedicationTaken(day, plans)
  }

  private async confirmMedication(date: string, plan: MedicationPlan): Promise<void> {
    const matches = (entry: PendingMedication): boolean => entry.date === date && sameMedication(entry.plan, plan)
    if (this.pendingMedications.some(matches)) { return }
    this.pendingMedications = this.pendingMedications.concat({ date, plan })
    try {
      const health = await this.module()
      await health.confirmMedication(date, [plan])
      this.medicationSaveVersion++
      if (this.medicationDay?.date === date) {
        this.medicationDay = markMedicationTaken(this.medicationDay, [plan])
      }
      this.refreshMedicationRecords(health)
    } finally {
      this.pendingMedications = this.pendingMedications.filter(entry => !matches(entry))
    }
  }

  /** 打开指标详情默认插件：切页后由 refresh 取该指标全量记录 */
  private async openMetric(metric: Metric): Promise<void> {
    this.detailMetric = metric
    this.page = HealthPage.Metric
    await this.refresh()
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

  private async syncDiary(full: boolean): Promise<void> {
    if (this.syncingDiary) { return }
    const run = ++this.diarySyncRun
    clearTimeout(this.diaryPanelTimer)
    this.diaryPanelTimer = -1
    this.syncingDiary = true
    this.diaryPanel = {}
    this.getUIContext().animateTo({ duration: 220, curve: Curve.EaseOut }, () => {
      this.diaryPanelHeight = DIARY_SYNC_PANEL_HEIGHT
    })
    let linger = 2000
    try {
      const health = await this.module()
      if (run !== this.diarySyncRun) { return }
      const summary = await health.syncDiary(full, (progress: DiarySyncProgress) => {
        if (run === this.diarySyncRun && this.syncingDiary) {
          this.diaryPanel = { progress }
        }
      })
      if (run !== this.diarySyncRun) { return }
      this.diaryPanel = { summary }
    } catch (error) {
      if (run !== this.diarySyncRun) { return }
      this.diaryPanel = { error: (error as Error).message || '请重试' }
      linger = 5000
    }
    this.syncingDiary = false
    this.diaryPanelTimer = setTimeout(() => {
      this.diaryPanelTimer = -1
      this.getUIContext().animateTo({ duration: 220, curve: Curve.EaseIn }, () => {
        this.diaryPanelHeight = 0
      })
    }, linger)
    this.refresh()
    this.refreshMedication()
  }

  build() {
    Column() {
      HealthScreen({
        records: this.records,
        trends: this.trends,
        stepRecords: this.stepRecords,
        workouts: this.workouts,
        medicationDay: this.displayedMedicationDay(),
        schedule: this.schedule,
        configRecords: this.configRecords,
        emptyConfigRecord: this.emptyConfigRecord,
        medicationPlans: this.medicationPlans,
        medicationRecords: this.medicationRecords,
        medicationError: this.medicationError,
        today: this.today,
        devices: this.devices,
        detailMetric: this.detailMetric,
        detailRecords: this.detailRecords,
        importing: this.importing,
        syncingDiary: this.syncingDiary,
        diaryPanel: this.diaryPanel,
        diaryPanelHeight: this.diaryPanelHeight,
        notice: this.notice,
        historyError: this.historyError,
        loading: this.loading,
        page: this.page,
        runner: this.runner,
        onNavigate: (page: HealthPage) => { this.page = page },
        onBack: () => { this.onBackPress() },
        onImport: () => { this.importSteps() },
        onSyncDiary: (full: boolean) => { this.syncDiary(full) },
        onRetry: () => {
          this.refresh()
          this.refreshMedication()
        },
        onRegisterPillbox: (serial: string) => this.registerPillbox(serial),
        onSaveMedicationPlan: (plan: MedicationPlan) => this.saveMedicationPlan(plan),
        onClearMedicationPlan: (device: string, compartment: number) => this.clearMedicationPlan(device, compartment),
        onSaveConfiguration: (original: MedicationConfigRecord[], records: MedicationConfigRecord[]) =>
          this.saveConfiguration(original, records),
        onConfirmMedication: (date: string, plan: MedicationPlan) => this.confirmMedication(date, plan),
        onOpenMetric: (metric: Metric) => { this.openMetric(metric) }
      })
    }.width('100%').height('100%')
  }
}
