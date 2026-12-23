import { invoke } from '@tauri-apps/api/core'
import { evaluateConfigFit, fitSignature, normalizeConfigFit, presetAdvice, trimEdits, type ConfigFit } from './budget'
import { icons } from './controls'
import { getLang, tText } from './i18n'
import type { Config, Hardware, LaunchOptions, Values } from './types'
import './vram-fit.css'

const STORAGE_KEY = 'dukkanPort.dismissedVramFit'
let dismissed: string | null = null
try {
  dismissed = localStorage.getItem(STORAGE_KEY)
} catch {
  // session only
}

export interface FitTrimUndo {
  signature: string
  dataDir: string
  undoLaunch: Partial<LaunchOptions>
  undoSettings: Values
}

let lastTrim: FitTrimUndo | undefined

function rememberDismissal(signature: string | null): void {
  dismissed = signature
  try {
    if (signature) localStorage.setItem(STORAGE_KEY, signature)
    else localStorage.removeItem(STORAGE_KEY)
  } catch {
    // session only
  }
}

export function clearFitTrimUndo(): void {
  lastTrim = undefined
}

export function getLastFitTrim(): FitTrimUndo | undefined {
  return lastTrim
}

export function setLastFitTrim(undo: FitTrimUndo | undefined): void {
  lastTrim = undo
}

export function currentFit(
  hardware: Hardware | undefined,
  hardwarePending: boolean,
  settingsLoaded: boolean,
  config: Config,
  combinedValues: Values,
): ConfigFit {
  const hw = settingsLoaded && !hardwarePending ? hardware : undefined
  if (hw) {
    const key = fitSignature(hw, config, combinedValues)
    if (dismissed && dismissed !== key) rememberDismissal(null)
    if (lastTrim && (lastTrim.signature !== key || lastTrim.dataDir !== config.paths.dataDir)) {
      lastTrim = undefined
    }
  }
  return evaluateConfigFit(hw, config, combinedValues)
}

export async function fetchLmbConfigFit(
  hardware: Hardware | undefined,
  hardwarePending: boolean,
  settingsLoaded: boolean,
  config: Config,
  combinedValues: Values,
): Promise<ConfigFit> {
  const local = currentFit(hardware, hardwarePending, settingsLoaded, config, combinedValues)
  try {
    const raw = await invoke<unknown>('lmb_config_fit')
    const normalized = normalizeConfigFit(raw)
    if (normalized && normalized.budget_gb > 0) {
      return normalized
    }
  } catch {
    // Graceful fallback to local evaluation when lmb_config_fit is unavailable.
  }
  return local
}

function formatNum(value: number): string {
  const locale = getLang() === 'ar' ? 'en-US' : getLang()
  return value.toLocaleString(locale, { maximumFractionDigits: 2 })
}

export function formatFitReason({ key, params }: ConfigFit['reasons'][number]): string {
  const template = tText(key)
  return template.replace(/\{(\d+)\}/g, (_match: string, idx: string) => {
    const val = params[Number(idx)] ?? ''
    return Number.isFinite(Number(val)) ? formatNum(Number(val)) : val
  })
}

export function dismissFitWarning(hardware: Hardware | undefined, config: Config, combinedValues: Values): void {
  const fit = evaluateConfigFit(hardware, config, combinedValues)
  if (fit.verdict === 'over') rememberDismissal(fitSignature(hardware, config, combinedValues))
  lastTrim = undefined
}

export function computeTrimPlan(
  hardware: Hardware | undefined,
  config: Config,
  combinedValues: Values,
): { applyLaunch: Partial<LaunchOptions>; applySettings: Values; undo: FitTrimUndo } | null {
  const fit = evaluateConfigFit(hardware, config, combinedValues)
  if (fit.verdict !== 'over' || !fit.trim_actions.length || lastTrim) return null
  const plan = trimEdits(config, combinedValues, fit.trim_actions)
  return {
    applyLaunch: plan.launch,
    applySettings: plan.settings,
    undo: {
      signature: fitSignature(
        hardware,
        { ...config, launch: { ...config.launch, ...plan.launch } },
        { ...combinedValues, ...plan.settings },
      ),
      dataDir: config.paths.dataDir,
      undoLaunch: plan.undoLaunch,
      undoSettings: plan.undoSettings,
    },
  }
}

function esc(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

function renderPressureSlice(fit: ConfigFit, percent: (gb: number) => number): string {
  const pressure = fit.dxgi_pressure_gb ?? 0
  if (pressure <= 0) return ''
  const label = getLang() === 'ar' ? 'تخفيض ميزانية النظام/التعريف' : 'OS/driver budget reduction'
  const start = percent(fit.budget_gb)
  const width = percent(pressure)
  const tip = `${label}: ${formatNum(pressure)} GB`
  return `<span class="fit-pressure" style="inset-inline-start:${start}%;width:${width}%" title="${esc(tip)}" aria-hidden="true"></span>`
}

function renderPressureLegend(fit: ConfigFit): string {
  const pressure = fit.dxgi_pressure_gb ?? 0
  if (pressure <= 0) return ''
  const label = getLang() === 'ar' ? 'تخفيض ميزانية النظام/التعريف' : 'OS/driver budget reduction'
  return `<span class="fit-pressure-key">${esc(label)} <bdi dir="ltr" class="ltr-isolate">-${esc(formatNum(pressure))}</bdi></span>`
}

export function renderFitBar(fit: ConfigFit): string {
  if (!fit.budget_gb) return ''
  const scale = Math.max(fit.estimated_gb, fit.total_vram_gb, fit.static_budget_gb ?? 0)
  const percent = (gb: number) => (scale > 0 ? (100 * gb) / scale : 0)
  const shade = (index: number) => `--shade:${[78, 48, 100, 59, 90, 52, 100][index] ?? 75}%`
  const parts = fit.segments
    .filter(part => part.gb > 0)
    .map((part, index) => `<i data-seg="${esc(part.id)}" style="width:${percent(Math.max(0, part.gb))}%;${shade(index)}"></i>`)
    .join('')
  const legend = fit.segments
    .map((part, index) => `<span data-seg="${esc(part.id)}" style="${shade(index)}">${esc(tText(part.labelKey))} <bdi dir="ltr" class="ltr-isolate">${esc(formatNum(part.gb))}</bdi></span>`)
    .join('')
  return `<div class="fit-meter ${fit.verdict}">
    <div class="fit-summary"><strong>${esc(tText('vramFit.title'))}</strong>
      <span>${esc(tText('vramFit.usageSummary', { used: formatNum(fit.estimated_gb), budget: formatNum(fit.budget_gb) }))}</span>
    </div>
    <div class="fit-track" aria-hidden="true" style="--limit:${percent(fit.budget_gb)}%">${parts}${renderPressureSlice(fit, percent)}</div>
    <div class="fit-legend">${legend}${renderPressureLegend(fit)}</div>
    ${fit.reasons.map(reason => `<div class="fit-reason">${esc(formatFitReason(reason))}</div>`).join('')}
  </div>`
}

const COMPACT_SEGMENT_KEYS: Record<string, string> = {
  console: 'vramFit.segBase',
  resolution: 'vramFit.segResolution',
  frame_generation: 'vramFit.segFrameGen',
  upscaler_mode: 'vramFit.segUpscalerMode',
  ray_reconstruction: 'vramFit.segRayRec',
  frame_warp: 'vramFit.segWarp',
  texture_detail: 'vramFit.segTextureDetail',
  alias_pool: 'vramFit.segAliasPool',
  title_copies: 'vramFit.segTitleCopies',
  rt_bvh: 'vramFit.segRtBvh',
}

function compactSegmentLabel(part: ConfigFit['segments'][number]): string {
  const key = COMPACT_SEGMENT_KEYS[part.id]
  return key ? tText(key) : tText(part.labelKey)
}

export function renderCompactFitMeter(fit: ConfigFit): string {
  if (!fit.budget_gb) return ''
  const scale = Math.max(fit.estimated_gb, fit.total_vram_gb, fit.static_budget_gb ?? 0)
  const percent = (gb: number) => (scale > 0 ? (100 * gb) / scale : 0)
  const shade = (index: number) => `--shade:${[78, 48, 100, 59, 90, 52, 100][index] ?? 75}%`
  const parts = fit.segments
    .filter(part => part.gb > 0)
    .map((part, index) => `<i data-seg="${esc(part.id)}" style="width:${percent(Math.max(0, part.gb))}%;${shade(index)}" title="${esc(compactSegmentLabel(part))}: ${esc(formatNum(part.gb))} GB"></i>`)
    .join('')
  const legend = fit.segments
    .map((part, index) => `<span data-seg="${esc(part.id)}" style="${shade(index)}">${esc(compactSegmentLabel(part))} <bdi dir="ltr" class="ltr-isolate">${esc(formatNum(part.gb))}</bdi></span>`)
    .join('')
  const dotCls = fit.verdict === 'over' ? 'bad' : fit.verdict === 'tight' ? 'warn' : 'ok'
  const statusKey =
    fit.verdict === 'over' ? 'vramFit.statusOver' : fit.verdict === 'tight' ? 'vramFit.statusTight' : 'vramFit.statusFits'
  const usage = tText('vramFit.compactUsage', {
    used: formatNum(fit.estimated_gb),
    budget: formatNum(fit.budget_gb),
    total: formatNum(fit.total_vram_gb),
  })
  const firstReason = fit.reasons[0]
  const reasonText = firstReason
    ? firstReason.key === presetAdvice
      ? tText('vramFit.heavyModeTip')
      : formatFitReason(firstReason)
    : ''
  const reason = reasonText ? `<span class="fit-compact-reason">${esc(reasonText)}</span>` : ''
  return `<div class="fit-meter is-compact ${fit.verdict}">
    <div class="fit-compact-head">
      <div class="fit-compact-title">
        <span class="dot ${dotCls}"></span>
        <strong>${esc(tText('vramFit.title'))}</strong>
        <span class="fit-compact-status">${esc(tText(statusKey))}</span>
      </div>
      <span class="fit-compact-usage">${esc(usage)}</span>
    </div>
    <div class="fit-track" aria-hidden="true" style="--limit:${percent(fit.budget_gb)}%">${parts}${renderPressureSlice(fit, percent)}</div>
    <div class="fit-compact-foot">
      <div class="fit-legend is-compact">${legend}${renderPressureLegend(fit)}</div>
      ${reason}
    </div>
    ${fit.nonlocalSpillGb > 0 ? `<div class="fit-spill-warn" role="status">${esc(tText('budget.nonlocalSpill'))}: <bdi dir="ltr" class="ltr-isolate">${esc(fit.nonlocalSpillGb.toFixed(2))} GB</bdi></div>` : ''}
  </div>`
}

export function renderFitHint(fit: ConfigFit): string {
  if (!fit.budget_gb || dismissed || (!lastTrim && fit.verdict !== 'over')) return ''
  const over = fit.verdict === 'over'
  return `<div class="fit-hint${over ? ' over' : ''}">
    <span>${esc(over ? formatFitReason(fit.reasons[0]) : tText('vramFit.trimmedDone'))}</span>
    ${
      lastTrim
        ? `<button type="button" class="link-btn" data-action="undo-fit">${esc(tText('vramFit.undo'))}</button>`
        : fit.trim_actions.length
          ? `<button type="button" class="link-btn" data-action="trim-fit">${esc(tText('vramFit.trimToFit'))}</button>`
          : ''
    }
    <button type="button" class="btn sm ghost icon-only" data-action="dismiss-fit" aria-label="${esc(tText('actions.dismissNotice'))}">${icons.close}</button>
  </div>`
}

export function renderHomeFitPill(fit: ConfigFit): string {
  if (!fit.budget_gb) return ''
  const dotCls = fit.verdict === 'over' ? 'bad' : fit.verdict === 'tight' ? 'warn' : 'ok'
  const label = tText('vramFit.homePill', { used: formatNum(fit.estimated_gb), budget: formatNum(fit.budget_gb) })
  const tip = fit.reasons.length ? formatFitReason(fit.reasons[0]) : tText('vramFit.title')
  return `<button type="button" class="fact-item clickable fit-fact-pill is-${fit.verdict}" data-action="open-vram-fit" title="${esc(tip)}">
    <span class="dot ${dotCls}"></span>
    <span>${esc(label)}</span>
  </button>`
}
