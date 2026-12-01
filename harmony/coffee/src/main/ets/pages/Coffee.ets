import { common } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { RecipeSummary, Xbloom, XbloomRecipe } from 'liblokiworkspace.so'
import { CoffeeCard, CoffeeListItem, CoffeeScreen } from '../CoffeeScreen'

export interface CoffeeDevice {
  endpointId: string
  online: boolean
}

export interface CoffeeSubscription {
  cancel(): void
}

export interface CoffeeHost {
  openXbloom(directory: string): Promise<Xbloom>
  watchDevice(changed: (device: CoffeeDevice | undefined) => void,
    failed: (message: string) => void): Promise<CoffeeSubscription>
}

function quantity(value: number | null, unit: string): string {
  return value === null ? '—' : String(value) + unit
}

function cupName(cup: string | null): string {
  return cup === 'xpod' ? 'xPod' : cup === 'omni' ? 'Omni' : cup === 'other' ? '其他杯型' : '杯型未填写'
}

function recipeItem(recipe: RecipeSummary): CoffeeListItem {
  const cup = cupName(recipe.cup_type)
  const model = recipe.model === 'studio' ? 'Studio' : recipe.model === 'original' ? 'Original' : ''
  const water = quantity(recipe.water_ml, ' mL')
  return {
    id: recipe.id,
    title: recipe.title,
    subtitle: [model, cup, recipe.pour_count + ' 段', water].filter(value => value.length > 0).join(' · '),
    overview: cup + ' · ' + recipe.pour_count + ' 段注水',
    amounts: [quantity(recipe.dose_g, ' g'), water].filter(value => value !== '—').join(' · ')
  }
}

function recipeCard(recipe: XbloomRecipe): CoffeeCard {
  const data = recipe.data
  const brew = data.parameters.brewing
  const cup = cupName(brew.cup_type)
  const pours = data.parameters.pours.map((pour, index) => {
    const stage = index === 0 ? '闷蒸' : '第 ' + (index + 1) + ' 段'
    const pattern = pour.pattern === 'center' ? '中心' : pour.pattern === 'spiral' ? '螺旋' :
      pour.pattern === 'circle' ? '环绕' : ''
    return [stage, quantity(pour.volume_ml, ' mL'), quantity(pour.temperature_c, ' °C'),
      quantity(pour.flow_ml_s, ' mL/s'), pattern,
      (pour.pause_s ?? 0) > 0 ? '等待 ' + pour.pause_s + ' s' : '',
      pour.vibrate_before ? '段前振动' : '', pour.vibrate_after ? '段后振动' : '']
      .filter(value => value.length > 0).join(' · ')
  })
  if (brew.bypass_enabled) {
    pours.push('旁路 · ' + quantity(brew.bypass_ml, ' mL') + ' · ' + quantity(brew.bypass_temp_c, ' °C'))
  }
  return {
    id: recipe.id,
    title: data.title,
    pourCount: data.parameters.pours.length,
    ratio: brew.water_ratio === null ? '—' : '1∶' + brew.water_ratio,
    water: quantity(brew.water_ml, ' mL'),
    cup,
    dose: quantity(brew.dose_g, ' g'),
    grinder: brew.grinder_enabled === false ? '关闭' : quantity(brew.grind_size, ''),
    rpm: brew.grinder_enabled === false ? '—' : quantity(brew.rpm, ' RPM'),
    notes: [data.coffee, data.roaster, data.origin, data.process, data.flavor_notes].filter(value => !!value).join(' · '),
    pours
  }
}

@Entry({ routeName: 'Coffee' })
@Component
struct Coffee {
  @State private recipes: CoffeeListItem[] = []
  @State private homeRecipes: CoffeeListItem[] = []
  @State private hasRecent: boolean = false
  @State private showingAll: boolean = false
  @State @Watch('updateSystemBars') private selected: CoffeeCard | undefined = undefined
  @State private notice: string = ''
  @State private syncing: boolean = false
  @State private canSync: boolean = false
  private computer: CoffeeDevice | undefined = undefined
  @State private query: string = ''
  private searchRequest: number = 0
  private detailRequest: number = 0
  private homeRequest: number = 0
  private observer?: CoffeeSubscription
  private module?: Xbloom
  private lifetime: number = 0
  private selection: number = 0
  private loadingCache: boolean = false

  onPageShow(): void {
    this.updateSystemBars()
    this.watch(++this.lifetime)
  }

  private updateSystemBars(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    window.getLastWindow(context).then((mainWindow) => {
      const color = this.selected ? '#F7F3EE' : '#2C241D'
      return mainWindow.setWindowSystemBarProperties({
        statusBarColor: '#00000000', statusBarContentColor: color,
        navigationBarColor: '#00000000', navigationBarContentColor: color
      })
    }).catch(() => {})
  }

  onPageHide(): void {
    this.lifetime += 1
    this.selection += 1
    this.loadingCache = false
    this.canSync = false
    this.syncing = false
    this.observer?.cancel()
    this.observer = undefined
  }

  aboutToDisappear(): void {
    this.onPageHide()
  }

  onBackPress(): boolean {
    if (this.selected) {
      this.closeDetail()
      return true
    }
    if (this.showingAll) {
      this.closeList()
      return true
    }
    return false
  }

  private async watch(lifetime: number): Promise<void> {
    const context = this.getUIContext().getHostContext()
    const host = this.getUIContext().getSharedLocalStorage()?.get<CoffeeHost>('coffeeHost')
    if (!host || !context) {
      this.notice = '无法打开本地配方'
      return
    }
    try {
      const module = await host.openXbloom(context.filesDir + '/cofee')
      if (lifetime !== this.lifetime) return
      this.module = module
      let initial = true
      const observer = await host.watchDevice(device => {
        if (lifetime !== this.lifetime) return
        this.updateComputer(device, initial)
        initial = false
      }, (message: string) => {
        if (lifetime === this.lifetime) this.notice = message
      })
      if (lifetime === this.lifetime) this.observer = observer
      else observer.cancel()
    } catch (_) {
      if (lifetime === this.lifetime) this.notice = '无法打开本地配方'
    }
  }

  private updateComputer(computer: CoffeeDevice | undefined, initial: boolean): void {
    const changed = computer?.endpointId !== this.computer?.endpointId
    this.computer = computer
    const online = computer?.online ?? false
    const reconnect = online && (!this.canSync || changed)
    this.canSync = online
    if (changed) {
      this.selection += 1
      this.syncing = false
      this.selected = undefined
      this.recipes = []
      this.homeRecipes = []
      this.hasRecent = false
      this.notice = ''
    }
    if (!computer) {
      this.notice = '请先在设备管理中选择并绑定电脑'
    } else if (changed || initial) {
      this.loadingCache = true
      this.loadRecipes()
    } else if (reconnect) {
      this.sync()
    }
  }

  private async search(query: string): Promise<boolean> {
    this.query = query
    const request = ++this.searchRequest
    const selection = this.selection
    try {
      const result = await this.module?.search(query)
      if (selection !== this.selection || request !== this.searchRequest || !result) return false
      if (result.kind !== 'ok') {
        this.notice = result.kind === 'remote' ? result.error.message : result.message
        return false
      }
      this.recipes = (result.data ?? []).map(recipeItem)
      this.notice = result.data === null && !this.canSync ? '电脑在线后可下载配方' : ''
      return true
    } catch (_) {
      if (selection === this.selection && request === this.searchRequest) this.notice = '无法读取本地配方，请重新同步'
      return false
    }
  }

  private async loadHome(): Promise<void> {
    const module = this.module
    if (!module) return
    const request = ++this.homeRequest
    const selection = this.selection
    try {
      const catalog = await module.search('')
      if (request !== this.homeRequest || selection !== this.selection) return
      if (catalog.kind !== 'ok') {
        this.notice = catalog.kind === 'remote' ? catalog.error.message : catalog.message
        return
      }
      const recipes = catalog.data ?? []
      this.homeRecipes = recipes.slice(0, 5).map(recipeItem)
      this.hasRecent = false
      this.notice = catalog.data === null && !this.canSync ? '电脑在线后可下载配方' : ''
      if (!recipes.length) return

      const logs = await module.brewLogs(50)
      if (request !== this.homeRequest || selection !== this.selection || logs.kind !== 'ok') return
      const catalogById = new Map<string, RecipeSummary>()
      recipes.forEach(recipe => catalogById.set(recipe.id, recipe))
      const recent: CoffeeListItem[] = []
      for (const log of logs.data) {
        const id = log.recipe_snapshot?.id
        const recipe = id ? catalogById.get(id) : undefined
        if (recipe) {
          recent.push(recipeItem(recipe))
          catalogById.delete(recipe.id)
          if (recent.length === 5) break
        }
      }
      if (recent.length > 0) {
        this.hasRecent = true
        this.homeRecipes = recent
      }
    } catch (_) {
      if (request === this.homeRequest && selection === this.selection && !this.homeRecipes.length) {
        this.notice = '无法读取本地配方，请重新同步'
      }
    }
  }

  private openList(): void {
    this.showingAll = true
    this.search(this.query)
  }

  private closeList(): void {
    this.showingAll = false
    this.searchRequest += 1
    this.detailRequest += 1
  }

  private async select(id: string): Promise<void> {
    const request = ++this.detailRequest
    const selection = this.selection
    try {
      const result = await this.module?.recipe(id)
      if (request !== this.detailRequest || selection !== this.selection || !result) return
      if (result.kind === 'ok') {
        this.selected = result.data ? recipeCard(result.data) : undefined
        if (!result.data) this.notice = '该配方已不可用'
      } else {
        this.notice = result.kind === 'remote' ? result.error.message : result.message
      }
    } catch (_) {
      if (request === this.detailRequest && selection === this.selection) this.notice = '无法读取配方详情'
    }
  }

  private closeDetail(): void {
    this.detailRequest += 1
    this.selected = undefined
  }

  private async loadRecipes(): Promise<void> {
    const selection = this.selection
    await this.loadHome()
    if (this.showingAll && selection === this.selection) await this.search(this.query)
    if (selection === this.selection) {
      this.loadingCache = false
      if (this.canSync) this.sync()
    }
  }

  private async sync(): Promise<void> {
    const module = this.module
    if (!module || !this.canSync || this.syncing || this.loadingCache) return
    const selection = this.selection
    this.syncing = true
    this.notice = ''
    try {
      const result = await module.sync()
      if (selection !== this.selection) return
      if (result.kind === 'ok') {
        const selectedId = this.selected?.id
        const detailRequest = this.detailRequest
        await this.loadHome()
        if (this.showingAll && selection === this.selection) await this.search(this.query)
        if (selectedId && selection === this.selection && detailRequest === this.detailRequest) {
          await this.select(selectedId)
        }
      } else {
        this.notice = result.kind === 'remote' ? result.error.message : result.message
      }
    } catch (_) {
      if (selection === this.selection) this.notice = '无法下载配方，请重试'
    } finally {
      if (selection === this.selection) this.syncing = false
    }
  }

  build() {
    Column() {
      CoffeeScreen({
        recipes: this.recipes, selected: this.selected, query: this.query,
        homeRecipes: this.homeRecipes, hasRecent: this.hasRecent, showingAll: this.showingAll,
        syncing: this.syncing, canSync: this.canSync, notice: this.notice,
        onSync: () => { this.sync() },
        onSelect: (id: string) => { this.select(id) },
        onSearch: (query: string) => { this.search(query) },
        onAll: () => { this.openList() },
        onBack: () => { this.onBackPress() }
      })
    }.width('100%').height('100%')
  }
}
