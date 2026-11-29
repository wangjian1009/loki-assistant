import { common } from '@kit.AbilityKit'
import { CoffeeCard, CoffeeHistory, CoffeeScreen } from 'coffee'
import { Coffee as CoffeeModule, CoffeeBrew, CoffeeRecipe, CoffeeResult, CoffeeSnapshot } from 'liblokiworkspace.so'
import { Application, ComputerDevice } from '../app/Application'
import { CoffeeBluetooth, findStudio } from '../app/CoffeeBluetooth'
import { StatusSubscription } from '../workspace/ServiceStatus'

function measure(value: number | null, unit: string): string {
  return value === null ? '—' : String(value) + unit
}

function recipeCard(recipe: CoffeeRecipe): CoffeeCard {
  const data = recipe.data
  const brew = data.brewing
  const cup = brew.cup_type === 'xpod' ? 'xPod' : brew.cup_type === 'omni' ? 'Omni' : brew.cup_type === 'other' ? '其他' : '杯型未填写'
  const pours = data.pours.map((pour, index) => {
    const label = index === 0 ? '闷蒸' : '第 ' + (index + 1) + ' 段'
    const pattern = pour.pattern === 'center' ? '中心' : pour.pattern === 'spiral' ? '螺旋' : pour.pattern === 'circle' ? '环绕' : '—'
    return [label, measure(pour.volume_ml, ' mL'), measure(pour.temperature_c, ' °C'),
      measure(pour.flow_ml_s, ' mL/s'), pattern, (pour.pause_s ?? 0) > 0 ? '等 ' + pour.pause_s + ' s' : ''].filter(item => !!item).join('  ·  ')
  })
  if (brew.bypass_enabled) pours.push('旁路  ·  ' + measure(brew.bypass_ml, ' mL') + '  ·  ' + measure(brew.bypass_temp_c, ' °C'))
  return {
    id: recipe.id, title: data.title,
    subtitle: cup + ' · ' + data.pours.length + ' 段 · ' + measure(brew.water_ml, ' mL'),
    summary: (brew.water_ratio === null ? '—' : '1 : ' + brew.water_ratio) + '  ·  ' + measure(brew.water_ml, ' mL') + '  ·  ' + cup,
    metrics: [measure(brew.dose_g, ' g') + ' 粉量',
      brew.grinder_enabled === false ? '预磨咖啡粉' : measure(brew.grind_size, '') + ' 档位',
      measure(brew.rpm, ' RPM')],
    pours, studio: data.model === 'studio', grind: brew.grinder_enabled !== false
  }
}

@Entry
@Component
struct Coffee {
  @State private page: string = 'home'
  @State private recipes: CoffeeCard[] = []
  @State private recent: CoffeeCard[] = []
  @State private history: CoffeeHistory[] = []
  @State private selected: CoffeeCard | undefined = undefined
  @State private pending: number = 0
  @State private canSync: boolean = false
  @State private syncing: boolean = false
  @State private recording: boolean = false
  @State private notice: string = ''
  @State private brewState: string = ''
  private returnPage: string = 'home'
  private endpoint: string = ''
  private visible: boolean = false
  private lifetime: number = 0
  private module?: CoffeeModule
  private devices?: StatusSubscription
  private bluetooth?: CoffeeBluetooth
  private brewing?: CoffeeBrew
  private refreshVersion: number = 0
  private brewVersion: number = 0

  onPageShow(): void {
    this.visible = true
    this.watch(++this.lifetime)
  }

  onPageHide(): void {
    this.visible = false
    this.canSync = false
    this.lifetime += 1
    this.devices?.cancel()
    this.devices = undefined
  }

  aboutToDisappear(): void {
    this.onPageHide()
    this.brewVersion += 1
    if (this.brewing) this.brewing.cancel()
    else this.bluetooth?.close()
  }

  onBackPress(): boolean {
    if (this.page === 'home') return false
    this.navigate('back')
    return true
  }

  private async watch(lifetime: number): Promise<void> {
    const application = AppStorage.get<Application>('lokiApplication')
    const directory = AppStorage.get<string>('lokiCoffeeDirectory')
    if (!application || !directory) return
    try {
      await application.prepare()
      const workspace = await application.workspace.open()
      if (lifetime !== this.lifetime) return
      this.module = workspace.openCoffee(directory)
      const subscription = await application.watchDevices((devices: ComputerDevice[]) => {
        if (lifetime !== this.lifetime) return
        const current = devices.find(device => device.active)
        const endpoint = current?.endpoint_id ?? ''
        const refresh = endpoint !== this.endpoint || this.refreshVersion === 0
        const online = current?.status === 'online'
        const cameOnline = online && (!this.canSync || refresh)
        if (refresh) {
          this.cancelBrew()
          this.endpoint = endpoint
          this.recipes = []
          this.recent = []
          this.history = []
          this.pending = 0
          this.notice = ''
          this.page = 'home'
          this.selected = undefined
          this.refreshLocal()
        }
        this.canSync = online
        if (cameOnline) this.sync()
      }, (message: string) => {
        if (lifetime === this.lifetime) this.notice = message
      })
      if (lifetime === this.lifetime) this.devices = subscription
      else subscription.cancel()
    } catch (_) {
      if (lifetime === this.lifetime) this.notice = '无法打开咖啡数据'
    }
  }

  private async refreshLocal(): Promise<void> {
    const version = ++this.refreshVersion
    try {
      const result = await this.module?.snapshot(this.endpoint)
      if (version === this.refreshVersion && result) this.applyResult(result)
    } catch (_) {
      if (version === this.refreshVersion) this.notice = '无法读取本地咖啡数据'
    }
  }

  private apply(snapshot: CoffeeSnapshot): void {
    this.recipes = snapshot.recipes.map(recipeCard)
    const recentIds: Set<string> = new Set()
    const recent: CoffeeCard[] = []
    this.history = snapshot.entries.map((entry): CoffeeHistory => {
      const recipe = this.recipes.find(item => item.id === entry.recipe_id)
      if (recipe && !recentIds.has(recipe.id)) {
        recent.push(recipe)
        recentIds.add(recipe.id)
      }
      const date = new Date(entry.brewed_at)
      return {
        id: entry.id, title: entry.title,
        date: date.toLocaleString(), method: entry.method === 'studio' ? 'Studio' : '手冲',
        note: entry.note ?? ''
      }
    })
    this.recent = recent
    this.pending = snapshot.pending
    if (this.selected) this.selected = this.recipes.find(recipe => recipe.id === this.selected?.id) ?? this.selected
  }

  private applyResult(result: CoffeeResult): boolean {
    if (result.snapshot) {
      this.apply(result.snapshot)
      return true
    }
    const error = result.error
    this.notice = error?.kind === 'remote' ? error.error.message : error?.message ?? '咖啡操作失败'
    return false
  }

  private async sync(): Promise<void> {
    const module = this.module
    if (!module || !this.canSync || this.syncing) return
    const endpoint = this.endpoint
    this.syncing = true
    this.notice = ''
    try {
      const result = await module.sync(endpoint)
      if (endpoint === this.endpoint) {
        this.refreshVersion += 1
        if (!this.applyResult(result)) {
          const local = await module.snapshot(endpoint)
          if (endpoint === this.endpoint && local.snapshot) this.apply(local.snapshot)
        }
      }
    } catch (_) {
      if (endpoint === this.endpoint) this.notice = '无法同步咖啡数据'
    } finally {
      this.syncing = false
      if (endpoint !== this.endpoint && this.canSync) this.sync()
    }
  }

  private navigate(page: string): void {
    if (page === 'back') {
      this.page = this.page === 'detail' ? this.returnPage : this.page === 'manual' ? 'journal' : 'home'
    } else {
      this.page = page
    }
    this.notice = ''
  }

  private select(id: string): void {
    const recipe = this.recipes.find(item => item.id === id)
    if (!recipe) return
    this.returnPage = this.page
    this.selected = recipe
    this.navigate('detail')
  }

  private async record(title: string, note: string, recipe: string): Promise<void> {
    const module = this.module
    if (!module || this.recording) return
    const endpoint = this.endpoint
    this.recording = true
    try {
      const result = await module.recordManual(endpoint, recipe || null, title, note || null)
      if (endpoint === this.endpoint && this.applyResult(result)) {
        this.navigate('journal')
        this.sync()
      }
    } catch (_) {
      this.notice = '无法保存咖啡日志'
    } finally {
      this.recording = false
    }
  }

  private cancelBrew(): void {
    if (this.brewing) {
      this.brewState = 'cancelling'
      this.brewing.cancel()
      return
    }
    this.brewVersion += 1
    this.bluetooth?.close()
    this.bluetooth = undefined
    this.brewState = ''
  }

  private async brew(): Promise<void> {
    const module = this.module
    const selected = this.selected
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    if (!module || !selected || this.brewState || !context) return
    const endpoint = this.endpoint
    const version = ++this.brewVersion
    this.brewState = 'connecting'
    this.notice = ''
    let bluetooth: CoffeeBluetooth | undefined
    try {
      const device = await findStudio(context)
      if (version !== this.brewVersion) return
      const transport = new CoffeeBluetooth(device)
      bluetooth = transport
      this.bluetooth = transport
      await transport.connect()
      if (version !== this.brewVersion) return
      const result = await new Promise<CoffeeResult>((resolve) => {
        this.brewing = module.brew(endpoint, selected.id,
          (bytes: Uint8Array) => transport.write(bytes), (timeout: number) => transport.read(timeout), () => {
            if (version === this.brewVersion && this.brewState !== 'cancelling') this.brewState = 'ready'
          }, resolve)
      })
      if (version === this.brewVersion && endpoint === this.endpoint && this.applyResult(result)) {
        this.notice = this.brewState === 'cancelling' ? '已结束冲煮准备' : '已开始冲煮并记录日志'
        if (this.visible) this.sync()
      }
    } catch (error) {
      if (version === this.brewVersion) this.notice = (error as Error).message || '无法连接咖啡机'
    } finally {
      bluetooth?.close()
      if (version === this.brewVersion) {
        this.bluetooth = undefined
        this.brewing = undefined
        this.brewState = ''
      }
    }
  }

  build() {
    Column() {
      CoffeeScreen({ title: $r('app.string.coffee_title'), page: this.page, recipes: this.recipes,
        recent: this.recent, history: this.history, selected: this.selected, pending: this.pending,
        syncing: this.syncing, canSync: this.canSync, notice: this.notice, brewState: this.brewState, recording: this.recording,
        onSync: () => { this.sync() }, onNavigate: (page: string) => { this.navigate(page) },
        onSelect: (id: string) => { this.select(id) }, onBrew: () => { this.brew() },
        onCancelBrew: () => { this.cancelBrew() },
        onRecord: (title: string, note: string, recipe: string) => { this.record(title, note, recipe) }
      })
    }.width('100%').height('100%')
  }
}
