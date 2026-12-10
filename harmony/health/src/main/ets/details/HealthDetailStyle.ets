interface HealthDetailStyle {
  title: number
  primaryValue: number
  value: number
  section: number
  body: number
  metadata: number
  glyph: number
  touchHeight: number
  controlHeight: number
  controlRadius: number
  pageInset: number
  cardInset: number
  cardRadius: number
  sectionGap: number
  controlGap: number
  workoutIcon: number
}

export const DETAIL: HealthDetailStyle = {
  title: 22,
  primaryValue: 28,
  value: 18,
  section: 15,
  body: 13,
  metadata: 12,
  glyph: 16,
  touchHeight: 44,
  controlHeight: 40,
  controlRadius: 10,
  pageInset: 16,
  cardInset: 12,
  cardRadius: 12,
  sectionGap: 12,
  controlGap: 8,
  workoutIcon: 36
}

export const DETAIL_CONTROL_REGION: Rectangle = {
  x: 0,
  y: (DETAIL.controlHeight - DETAIL.touchHeight) / 2,
  width: '100%',
  height: DETAIL.touchHeight
}
