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

export const SUPPORTED_THEME_PRESETS = ['vice-dusk', 'dukkan'] as const

export type ThemePresetId = (typeof SUPPORTED_THEME_PRESETS)[number]

/** Apply the unified Vice Dusk theme and clear any stale inline CSS overrides. */
export function applyThemeToDocument(_theme?: Theme): void {
  const root = document.documentElement
  root.dataset.theme = 'vice-dusk'
  for (const key of THEME_CSS_VARS) {
    root.style.removeProperty('--' + key)
  }
}
