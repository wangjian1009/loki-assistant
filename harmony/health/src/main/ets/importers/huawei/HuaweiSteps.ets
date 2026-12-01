import { common } from '@kit.AbilityKit'
import { authentication } from '@kit.AccountKit'
import { BusinessError } from '@kit.BasicServicesKit'
import { healthStore } from '@kit.HealthServiceKit'

export interface StepTotal {
  date: string
  steps: number
}

function localDay(now: Date, offset: number): Date {
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() + offset, 12)
}

function isoDay(date: Date): string {
  return date.getFullYear().toString().padStart(4, '0') + '-' +
    (date.getMonth() + 1).toString().padStart(2, '0') + '-' + date.getDate().toString().padStart(2, '0')
}

function sdkDay(date: Date): string {
  return (date.getMonth() + 1).toString().padStart(2, '0') + '/' +
    date.getDate().toString().padStart(2, '0') + '/' + date.getFullYear().toString()
}

function providerDay(value: string): string {
  const fields = value.split('/')
  if (fields.length !== 3) { throw new Error('华为运动健康返回了无效的步数日期') }
  return fields[2] + '-' + fields[0].padStart(2, '0') + '-' + fields[1].padStart(2, '0')
}

function readableError(error: BusinessError, operation: string): Error {
  const detail = typeof error.code === 'number' ? '（' + error.code.toString() + '）' : ''
  switch (error.code) {
    case 201:
      return new Error(operation + '时权限校验失败' + detail + '。请核对应用的运动健康权限、Client ID 和签名公钥指纹。')
    case 1002701001:
      return new Error('暂时无法连接华为运动健康，请检查网络后重试。')
    case 1002702001:
    case 1002702002:
      return new Error('无法读取华为账号，请在系统设置中确认登录状态。')
    case 1002703001:
      return new Error('请在华为运动健康中完成隐私授权后重试。')
    default:
      return new Error(operation + '失败' + detail + '。请稍后重试。')
  }
}

export class HuaweiSteps {
  private readonly context: common.UIAbilityContext
  private readonly save: (openId: string, totals: StepTotal[]) => Promise<number>

  constructor(context: common.UIAbilityContext, save: (openId: string, totals: StepTotal[]) => Promise<number>) {
    this.context = context
    this.save = save
  }

  async importSteps(): Promise<number> {
    if (!canIUse('SystemCapability.Health.HealthStore')) {
      throw new Error('此设备暂不支持读取华为运动健康记录。')
    }
    await this.authorize()
    const account = await this.account()

    const today = localDay(new Date(), 0)
    const totals = await this.read(localDay(today, -29), today)
    if (await this.account() !== account) {
      throw new Error('华为账号已切换，请重新导入。')
    }
    return this.save(account, totals)
  }

  private async account(): Promise<string> {
    const provider = new authentication.HuaweiIDProvider()
    const request = provider.createLoginWithHuaweiIDRequest()
    request.forceLogin = false
    const controller = new authentication.AuthenticationController(this.context)
    let result: authentication.LoginWithHuaweiIDResponse
    try {
      result = await controller.executeRequest(request) as authentication.LoginWithHuaweiIDResponse
    } catch (error) {
      throw readableError(error as BusinessError, '获取华为账号标识')
    }
    const id = result.data?.openID
    if (!id) { throw new Error('无法识别当前华为账号。') }
    return id
  }

  private async authorize(): Promise<void> {
    const activity = healthStore.samplePointHelper.dailyActivities.DATA_TYPE
    const request: healthStore.AuthorizationRequest = {
      readDataTypes: [activity],
      writeDataTypes: []
    }
    try {
      await healthStore.init(this.context)
    } catch (error) {
      throw readableError(error as BusinessError, '初始化华为运动健康')
    }
    try {
      const existing = await healthStore.getAuthorizations(request)
      if (existing.readDataTypes.some(type => type.id === activity.id)) { return }
    } catch (error) {
      const problem = error as BusinessError
      if (problem.code !== 201 && problem.code !== 1002702001) {
        throw readableError(problem, '查询步数授权')
      }
    }
    try {
      const granted = await healthStore.requestAuthorizations(this.context, request)
      if (granted.readDataTypes.some(type => type.id === activity.id)) { return }
    } catch (error) {
      throw readableError(error as BusinessError, '申请步数授权')
    }
    throw new Error('步数读取未获授权。')
  }

  private async read(start: Date, end: Date): Promise<StepTotal[]> {
    const query: healthStore.AggregateRequest<healthStore.healthFields.DailyActivitiesAggregation> = {
      dataType: healthStore.samplePointHelper.dailyActivities.DATA_TYPE,
      startLocalDate: sdkDay(start),
      endLocalDate: sdkDay(end),
      groupBy: { unitType: healthStore.GroupUnitType.DAY, duration: 1 },
      metrics: { step: ['sum'] }
    }
    let rows: healthStore.AggregateResult<healthStore.healthFields.DailyActivitiesAggregation>[]
    try {
      rows = await healthStore.aggregateData<healthStore.AggregateResult<
        healthStore.healthFields.DailyActivitiesAggregation>>(query)
    } catch (error) {
      throw readableError(error as BusinessError, '读取步数')
    }
    const totals: StepTotal[] = []
    for (const row of rows) {
      const steps = row.fields.step?.sum
      if (steps === undefined) { continue }
      if (!Number.isSafeInteger(steps) || steps < 0 || steps > 4294967295) {
        throw new Error('华为运动健康返回了无效的步数。')
      }
      const date = providerDay(row.localDate)
      if (date < isoDay(start) || date > isoDay(end)) { continue }
      totals.push({ date: date, steps: steps })
    }
    return totals
  }
}
