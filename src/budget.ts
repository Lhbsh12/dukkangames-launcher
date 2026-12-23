import { allowsNative, defaultUpscalerMode, outputSize } from './controls'
import type { Config, Hardware, LaunchOptions, Values } from './types'

export type FitSegment = { id: string; labelKey: string; gb: number; kind: 'base' | 'feature' | 'experimental' }
export type FitReason = { key: string; params: string[] }
export const presetAdvice = 'DLSS preset {0} is demanding on this GPU. Try preset K.'
const tightMargin = 55

// Frame generation local memory costs (hundredths of a GB). Keep in sync with src-tauri/src/budget.rs.
const fgDlss2x = 45
const fgDlss3x = 60
const fgDlss4x = 75
const fgDlss5x = 90
const fgDlss6x = 105
// XeSS FG allocates explicit interpolation/optical-flow surfaces alongside the frame queue.
const fgXess2x = 45
const fgXess3x = 60
const fgXess4x = 75
const fgXess5x = 90
const fgXess6x = 105

// Calibrated D3D12 local runtime overhead (hundredths of a GB), measured on
// RTX 3070 8 GB A0 zero-mods baseline (local_usage_mib peak 5,443 MiB,
// nonlocal_usage_mib peak 981 MiB). Keep in sync with src-tauri/src/budget.rs
// so runtime calibration updates one place per side.
const aliasPoolOverhead = 69 // 0.69 GB (~690 MiB pool.alias_pool; fixed baseline, LARP_ALIAS_SHARE)
const titleCopiesFedHeapOverhead = 84 // 0.84 GB (~654 MiB title copies + ~182 MiB fed heap)
const rtBvhPoolOverhead = 16 // 0.16 GB (~162 MiB hardware RT BVH/pools when bvh_quality != "off")

const trims = [
  ['ray_reconstruction', 'off'],
  ['frame_warp', 'off'],
  ['dlssInt8', 'off'],
  ['dlssPreset', 'default'],
  ['frame_generation', 'off'],
  ['upscaler_mode', 'performance'],
  ['console', 'series-s'],
] as const
export type TrimKey = typeof trims[number][0]
export type TrimAction = { key: TrimKey; value: string }
type LaunchTrimKey = Extract<TrimKey, keyof LaunchOptions>

function isLaunchTrim(key: TrimKey): key is LaunchTrimKey {
  return key === 'console' || key === 'dlssPreset' || key === 'dlssInt8'
}

type HardwareWithBudget = Hardware & {
  vramBudgetBytes?: number | null
}

export interface ConfigFit {
  verdict: 'fits' | 'tight' | 'over'
  estimated_gb: number
  budget_gb: number
  total_vram_gb: number
  static_budget_gb?: number
  dxgi_pressure_gb?: number
  nonlocalSpillGb: number
  arch: Hardware['arch']
  segments: FitSegment[]
  flagged_controls: string[]
  reasons: FitReason[]
  trim_actions: TrimAction[]
}

/** Resolves the effective frame generator matching `process.rs` precedence. */
function effectiveFrameGenerator(autoTuneMode: string | undefined, launch: LaunchOptions, values: Values): string {
  const rawLaunch = (launch.frameGenerator ?? '').trim()
  const launchFg = !rawLaunch || rawLaunch === 'auto' || rawLaunch === 'default' ? undefined : rawLaunch
  const rawSaved = (values.frame_generator ?? values.fg_backend ?? '').trim()
  const savedFg = !rawSaved || rawSaved === 'default' ? undefined : rawSaved
  const chosen = autoTuneMode === 'profile' ? (launchFg ?? savedFg) : (savedFg ?? launchFg)
  return chosen ?? 'default'
}

function bytesToHundredthsGb(bytes: number | null | undefined): number {
  if (!bytes || !Number.isFinite(bytes) || bytes <= 0) return 0
  const b = BigInt(Math.trunc(bytes))
  return Number((b * 100n + 536_870_912n) / 1_073_741_824n)
}

/** Keep integer hundredths in sync with src-tauri/src/budget.rs. */
function outputCost(output: string): number {
  if (!/^\d+x\d+$/.test(output)) return 0
  const [w, h] = output.split('x').map(Number)
  if (w > 65535 || h > 65535) return 0
  const pixels = w * h
  const linear = (p: number, cost: number, span: number) => Math.floor((p * cost + Math.floor(span / 2)) / span)
  return pixels <= 3_686_400
    ? linear(Math.max(0, pixels - 2_073_600), 50, 1_612_800)
    : 50 + linear(pixels - 3_686_400, 60, 4_608_000)
}

function measure(hw: Hardware | undefined, launch: LaunchOptions, values: Values, autoTuneMode?: string): ConfigFit {
  const arch = hw?.arch ?? 'unknown'
  const x = launch.console === 'series-x'
  const output = outputSize(launch.console, launch.resolution)
  const nvidia = hw?.vendorId === 0x10de || ['turing', 'ampere', 'ada', 'blackwell'].includes(arch)
  const up = values.upscaler ?? 'default'
  const dlss = nvidia && (up === 'dlss' || up === 'dlss-rr' || up === 'default')
  const rr = dlss && (up === 'dlss-rr' || values.ray_reconstruction === 'on')
  const mode = values.upscaler_mode ?? 'default'
  const effective =
    mode === 'default' || mode === 'auto'
      ? defaultUpscalerMode(launch.console)
      : mode === 'native' && !allowsNative(launch.console, launch.resolution, up, nvidia)
        ? 'quality'
        : mode
  const frameGenerator = effectiveFrameGenerator(autoTuneMode, launch, values)
  const fgMult = values.frame_generation ?? values.fg_multiplier ?? 'off'
  const fg =
    frameGenerator === 'xess'
      ? fgMult === '2x'
        ? fgXess2x
        : fgMult === '3x'
          ? fgXess3x
          : fgMult === '4x'
            ? fgXess4x
            : fgMult === '5x'
              ? fgXess5x
              : fgMult === '6x'
                ? fgXess6x
                : 0
      : fgMult === '2x'
        ? fgDlss2x
        : fgMult === '3x'
          ? fgDlss3x
          : fgMult === '4x'
            ? fgDlss4x
            : fgMult === '5x'
              ? fgDlss5x
              : fgMult === '6x'
                ? fgDlss6x
                : 0
  const segments: FitSegment[] = []
  let estimate = 0
  function add(id: string, labelKey: string, cost: number, kind: FitSegment['kind']) {
    if (!cost) return
    estimate = Math.max(0, estimate + cost)
    segments.push({ id, labelKey, gb: cost / 100, kind })
  }
  add('console', x ? 'Series X' : 'Series S', x ? 385 : 355, 'base')
  add('resolution', 'Resolution', outputCost(output), 'base')
  add('alias_pool', 'Alias pool', aliasPoolOverhead, 'base')
  add('title_copies', 'Title copies / fed heap', titleCopiesFedHeapOverhead, 'base')
  if ((values.bvh_quality ?? 'default') !== 'off') {
    add('rt_bvh', 'Hardware RT BVH', rtBvhPoolOverhead, 'base')
  }
  if (rr) add('ray_reconstruction', 'Ray Reconstruction', 90, 'experimental')
  add('frame_generation', 'Frame generation', fg, 'feature')
  if (nvidia && up !== 'off' && values.frame_warp === 'on' && (!fg || ['default', 'dlss', 'auto'].includes(frameGenerator))) {
    add('frame_warp', 'Reflex 2 Frame Warp', 25, 'experimental')
  }
  if (dlss) {
    add(
      'upscaler_mode',
      'Upscaler mode',
      effective === 'quality'
        ? 15
        : effective === 'ultra quality' || effective === 'ultra-quality'
          ? 30
          : effective === 'native'
            ? 45
            : 0,
      'feature',
    )
  }
  const texDetail = values.texture_detail ?? 'default'
  const texSaving =
    texDetail === '1 level down' || texDetail === '-1'
      ? -70
      : texDetail === '2 levels down' || texDetail === '-2'
        ? -120
        : 0
  add('texture_detail', 'Texture detail', texSaving, 'feature')

  const total = bytesToHundredthsGb(hw?.vramBytes)
  const staticBudget = Math.floor((total * 88 + 50) / 100)
  const dxgiBytes = (hw as HardwareWithBudget | undefined)?.vramBudgetBytes
  const dxgiBudget = dxgiBytes && dxgiBytes > 0 ? bytesToHundredthsGb(dxgiBytes) : 0
  const budget = dxgiBudget > 0 ? dxgiBudget : staticBudget
  const dxgiPressure = dxgiBudget > 0 ? Math.max(0, staticBudget - dxgiBudget) : 0
  const nonlocalSpill = budget > 0 ? Math.max(0, estimate - budget) : 0
  const over = budget > 0 && estimate >= budget
  const tight = budget > 0 && estimate + tightMargin >= budget
  const flagged_controls: string[] = []
  const reasons: FitReason[] = []
  if (tight) {
    flagged_controls.push(
      ...segments
        .filter(s => s.gb > 0)
        .map(s => s.id)
        .filter(id => (id !== 'console' || x) && id !== 'alias_pool' && id !== 'title_copies' && id !== 'rt_bvh'),
    )
    reasons.push({
      key: over ? 'Estimated VRAM use meets or exceeds the usable budget of {0} GB.' : 'At most {0} GB of VRAM headroom.',
      params: [String((over ? budget : tightMargin) / 100)],
    })
  }
  // RR uses its own model. A forced INT8 model takes precedence over the SR preset.
  const int8Preset = ['m-int8', 'm-perf'].includes(launch.dlssInt8)
    ? 'M'
    : ['l-int8', 'l-perf'].includes(launch.dlssInt8)
      ? 'L'
      : undefined
  const presetUpper = (int8Preset ?? (launch.dlssPreset && launch.dlssPreset !== 'default' ? launch.dlssPreset : values.dlss_preset) ?? '').toUpperCase()
  const compute = budget > 0 && dlss && !rr && (arch === 'turing' || arch === 'ampere') && ['M', 'L'].includes(presetUpper)
  if (compute) {
    flagged_controls.push(int8Preset ? 'dlssInt8' : 'dlssPreset')
    reasons.push({ key: presetAdvice, params: [presetUpper] })
  }
  return {
    verdict: over ? 'over' : tight || compute ? 'tight' : 'fits',
    estimated_gb: estimate / 100,
    budget_gb: budget / 100,
    total_vram_gb: total / 100,
    static_budget_gb: staticBudget / 100,
    dxgi_pressure_gb: dxgiPressure / 100,
    nonlocalSpillGb: nonlocalSpill / 100,
    arch,
    segments,
    flagged_controls,
    reasons,
    trim_actions: [],
  }
}

export function evaluateConfigFit(hw: Hardware | undefined, config: Config, settings: Values): ConfigFit {
  const launch = { ...config.launch }
  const values: Values = { ...settings }
  const fit = measure(hw, launch, values, config.autoTuneMode)
  let current = fit
  for (const [key, value] of trims) {
    if (current.verdict === 'fits') break
    if (current.verdict !== 'over' && key !== 'dlssInt8' && key !== 'dlssPreset') continue
    if (!current.flagged_controls.includes(key)) continue
    if (key === 'ray_reconstruction' && values.upscaler === 'dlss-rr') {
      values.upscaler = 'dlss'
    }
    if (isLaunchTrim(key)) launch[key] = value
    else values[key] = value
    fit.trim_actions.push({ key, value })
    current = measure(hw, launch, values, config.autoTuneMode)
  }
  return fit
}


export function fitSignature(hw: Hardware | undefined, config: Config, settings: Values): string {
  const launch = {
    console: config.launch.console,
    resolution: config.launch.resolution,
    dlssPreset: config.launch.dlssPreset,
    dlssInt8: config.launch.dlssInt8,
    frameGenerator: config.launch.frameGenerator,
  }
  const relevantSettings = ['upscaler', 'upscaler_mode', 'ray_reconstruction', 'frame_generation', 'frame_generator', 'frame_warp', 'texture_detail', 'bvh_quality']
  const picked = Object.fromEntries(relevantSettings.map(k => [k, settings[k] ?? 'default']))
  const vramBudgetBytes = (hw as HardwareWithBudget | undefined)?.vramBudgetBytes ?? 0
  return JSON.stringify({
    gpu: hw?.gpu ?? '',
    vendorId: hw?.vendorId ?? null,
    vram: hw?.vramBytes ?? 0,
    vramBudgetBytes,
    arch: hw?.arch ?? 'unknown',
    autoTuneMode: config.autoTuneMode,
    launch,
    picked,
  })
}

export function trimEdits(config: Config, settings: Values, trimActions: TrimAction[]): {
  launch: Partial<LaunchOptions>
  settings: Values
  undoLaunch: Partial<LaunchOptions>
  undoSettings: Values
} {
  const launch: Partial<LaunchOptions> = {}
  const nextSettings: Values = {}
  const undoLaunch: Partial<LaunchOptions> = {}
  const undoSettings: Values = {}
  for (const { key, value } of trimActions) {
    if (isLaunchTrim(key)) {
      undoLaunch[key] = config.launch[key]
      launch[key] = value
    } else {
      if (key === 'ray_reconstruction' && settings.upscaler === 'dlss-rr') {
        undoSettings.upscaler = 'dlss-rr'
        nextSettings.upscaler = 'dlss'
      }
      undoSettings[key] = settings[key] ?? 'default'
      nextSettings[key] = value
    }
  }
  return { launch, settings: nextSettings, undoLaunch, undoSettings }
}

export function normalizeConfigFit(raw: unknown): ConfigFit | null {
  if (!raw || typeof raw !== 'object') return null
  const r = raw as Record<string, unknown>
  const verdict = r.verdict
  if (verdict !== 'fits' && verdict !== 'tight' && verdict !== 'over') return null
  const num = (k: string, fallback = 0): number => {
    const v = r[k]
    return typeof v === 'number' && Number.isFinite(v) ? v : fallback
  }
  return {
    verdict,
    estimated_gb: num('estimated_gb'),
    budget_gb: num('budget_gb'),
    total_vram_gb: num('total_vram_gb'),
    static_budget_gb: typeof r.static_budget_gb === 'number' ? r.static_budget_gb : undefined,
    dxgi_pressure_gb: typeof r.dxgi_pressure_gb === 'number' ? r.dxgi_pressure_gb : undefined,
    nonlocalSpillGb: num('nonlocalSpillGb', num('nonlocal_spill_gb', 0)),
    arch: (typeof r.arch === 'string' ? r.arch : 'unknown') as Hardware['arch'],
    segments: Array.isArray(r.segments) ? (r.segments as FitSegment[]) : [],
    flagged_controls: Array.isArray(r.flagged_controls) ? (r.flagged_controls as string[]) : [],
    reasons: Array.isArray(r.reasons) ? (r.reasons as FitReason[]) : [],
    trim_actions: Array.isArray(r.trim_actions) ? (r.trim_actions as TrimAction[]) : [],
  }
}
