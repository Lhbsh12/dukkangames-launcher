import type { Theme } from './types'

const THEME_CSS_VARS = [
  'bg',
  'bg-elevated',
  'surface',
  'surface-hover',
  'border',
  'border-strong',
  'fg',
  'fg-muted',
  'fg-subtle',
  'accent',
  'accent-text',
  'accent-fg',
  'ok',
  'warn',
  'danger',
] as const

const VC_COLOR_MIRROR: Partial<Record<(typeof THEME_CSS_VARS)[number], string>> = {
  bg: 'vc-bg',
  surface: 'vc-surface-solid',
  border: 'vc-border',
  'border-strong': 'vc-border-strong',
  fg: 'vc-fg',
  'fg-muted': 'vc-fg-muted',
  'fg-subtle': 'vc-fg-subtle',
  accent: 'vc-accent',
  ok: 'vc-ok',
  warn: 'vc-warn',
  danger: 'vc-danger',
}

export const SUPPORTED_THEME_PRESETS = ['dukkan', 'vice-dusk', 'leonida-keys', 'jason-lucia'] as const

export type ThemePresetId = (typeof SUPPORTED_THEME_PRESETS)[number]

export function normalizeThemePreset(preset?: string | null): ThemePresetId {
  const norm = (preset ?? '').trim().toLowerCase()
  return (SUPPORTED_THEME_PRESETS as readonly string[]).includes(norm)
    ? (norm as ThemePresetId)
    : 'dukkan'
}

/** Apply the selected theme preset plus any valid #RRGGBB custom token overrides. */
export function applyThemeToDocument(theme?: Theme): void {
  const root = document.documentElement
  root.dataset.theme = normalizeThemePreset(theme?.preset)
  for (const key of THEME_CSS_VARS) {
    root.style.removeProperty('--' + key)
    const vcKey = VC_COLOR_MIRROR[key]
    if (vcKey) root.style.removeProperty('--' + vcKey)
  }
  const colors = theme?.colors
  if (!colors || typeof colors !== 'object') return
  for (const [key, raw] of Object.entries(colors)) {
    if (typeof raw !== 'string') continue
    const val = raw.trim()
    if (!(THEME_CSS_VARS as readonly string[]).includes(key)) continue
    if (!/^#[0-9a-fA-F]{6}$/.test(val)) continue
    root.style.setProperty('--' + key, val)
    const vcKey = VC_COLOR_MIRROR[key as (typeof THEME_CSS_VARS)[number]]
    if (vcKey) root.style.setProperty('--' + vcKey, val)
  }
}
