import { WorkoutRecord } from 'liblokiworkspace.so'

export interface WorkoutTotals {
  count: number
  seconds: number
  kilometers: number
  kilocalories: number | null
}

export interface WorkoutActivityTotals {
  activity: string
  totals: WorkoutTotals
}

export interface WorkoutMonth {
  month: string
  offset: number
  totals: WorkoutTotals
  activities: WorkoutActivityTotals[]
  records: WorkoutRecord[]
}

export interface WorkoutHistoryData {
  totals: WorkoutTotals
  months: WorkoutMonth[]
}

export function workoutSeconds(duration: string): number {
  const parts = duration.split(':')
  if (parts.length !== 3) { return 0 }
  const seconds = Number(parts[0]) * 3600 + Number(parts[1]) * 60 + Number(parts[2])
  return Number.isFinite(seconds) && seconds > 0 ? seconds : 0
}

/** 单次运动的显示时长取整到分钟。 */
export function workoutDurationLabel(duration: string): string {
  const seconds = workoutSeconds(duration)
  if (seconds === 0) { return '—' }
  const minutes = Math.floor(seconds / 60)
  if (minutes === 0) { return '不到 1 分钟' }
  const hours = Math.floor(minutes / 60)
  const remainder = minutes % 60
  if (hours === 0) { return minutes.toString() + ' 分钟' }
  return hours.toString() + ' 小时' + (remainder > 0 ? ' ' + remainder.toString() + ' 分钟' : '')
}

function quantity(value: string | undefined, unit: string): number | null {
  const suffix = ' ' + unit
  if (!value || !value.endsWith(suffix)) { return null }
  const amount = Number(value.slice(0, -suffix.length))
  return Number.isFinite(amount) && amount >= 0 ? amount : null
}

export function workoutDistance(record: WorkoutRecord): number {
  return quantity(record.distance, 'km') ?? 0
}

export function workoutEnergy(record: WorkoutRecord): number | null {
  return quantity(record.energy, 'kcal')
}

function emptyTotals(): WorkoutTotals {
  return { count: 0, seconds: 0, kilometers: 0, kilocalories: null }
}

function addWorkout(totals: WorkoutTotals, seconds: number, distance: number, energy: number | null): void {
  totals.count++
  totals.seconds += seconds
  totals.kilometers += distance
  if (energy !== null) {
    totals.kilocalories = (totals.kilocalories ?? 0) + energy
  }
}

/** 输入来自按日期和开始时间倒序的本机运动查询。offset 用于先分组统计，再分页显示。 */
export function workoutHistoryData(records: WorkoutRecord[], activity: string, year: string): WorkoutHistoryData {
  const totals = emptyTotals()
  const months: WorkoutMonth[] = []
  let month: WorkoutMonth | undefined
  let activities = new Map<string, WorkoutActivityTotals>()
  for (const record of records) {
    if ((activity !== '' && record.activity !== activity) || (year !== '' && record.date.slice(0, 4) !== year)) {
      continue
    }
    const key = record.date.slice(0, 7)
    if (month === undefined || month.month !== key) {
      month = { month: key, offset: totals.count, totals: emptyTotals(), activities: [], records: [] }
      months.push(month)
      activities = new Map<string, WorkoutActivityTotals>()
    }
    let group = activities.get(record.activity)
    if (group === undefined) {
      group = { activity: record.activity, totals: emptyTotals() }
      activities.set(record.activity, group)
      month.activities.push(group)
    }
    const seconds = workoutSeconds(record.duration)
    const distance = workoutDistance(record)
    const energy = workoutEnergy(record)
    addWorkout(totals, seconds, distance, energy)
    addWorkout(month.totals, seconds, distance, energy)
    addWorkout(group.totals, seconds, distance, energy)
    month.records.push(record)
  }
  return { totals, months }
}
