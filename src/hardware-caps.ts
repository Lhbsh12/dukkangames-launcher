import type { Hardware } from './types'

/** Exact supported resolutions from `vendor_title_settings.rs` (no invalid 1600x900). */
export const SUPPORTED_RESOLUTIONS = [
  '1280x720',
  '1664x936',
  '1920x1080',
  '1920x1200',
  '2560x1080',
  '2560x1440',
  '2560x1600',
  '3440x1440',
  '3840x1600',
  '3840x2160',
  '5120x1440',
  '5120x2160',
] as const

export const QUICK_RESOLUTIONS = [
  '1280x720',
  '1920x1080',
  '2560x1440',
  '3840x2160',
] as const

function parseResolution(res: string): { w: number; h: number } | null {
  const m = /^(\d+)x(\d+)$/.exec(res.trim())
  if (!m) return null
  const w = Number(m[1])
  const h = Number(m[2])
  if (!Number.isFinite(w) || !Number.isFinite(h) || w <= 0 || h <= 0) return null
  return { w, h }
}

/** Returns detected maximum monitor dimensions, safely defaulting to 1920x1080 if unknown. */
export function getMonitorMaxBounds(hw: Hardware | null | undefined): { maxW: number; maxH: number } {
  const mw = hw?.monitorMaxWidth
  const mh = hw?.monitorMaxHeight
  if (typeof mw === 'number' && typeof mh === 'number' && mw > 0 && mh > 0) {
    return { maxW: mw, maxH: mh }
  }
  return { maxW: 1920, maxH: 1080 }
}

export function monitorMaxLabel(hw: Hardware | null | undefined): string {
  const { maxW, maxH } = getMonitorMaxBounds(hw)
  return `${maxW}×${maxH}`
}

/** Strictly caps selectable resolutions to the user's monitor maximum, always keeping at least 1280x720. */
export function allowedResolutions(
  hw: Hardware | null | undefined,
  mode: 'quick' | 'advanced',
): string[] {
  const baseList = mode === 'quick' ? QUICK_RESOLUTIONS : SUPPORTED_RESOLUTIONS
  const { maxW, maxH } = getMonitorMaxBounds(hw)
  const filtered = baseList.filter((r) => {
    const parsed = parseResolution(r)
    return parsed !== null && parsed.w <= maxW && parsed.h <= maxH
  })
  if (filtered.length === 0) return ['1280x720']
  return filtered
}

/** Clamps a resolution string into `allowed`, preferring the highest entry <= 1920x1080. */
export function clampResolution(current: string | undefined, allowed: string[]): string {
  if (current && allowed.includes(current)) return current
  const cap = 1920 * 1080
  let best = allowed[0] ?? '1280x720'
  let bestPx = 0
  for (const r of allowed) {
    const parsed = parseResolution(r)
    if (!parsed) continue
    const px = parsed.w * parsed.h
    if (px <= cap && px > bestPx) {
      best = r
      bestPx = px
    }
  }
  if (bestPx === 0 && allowed.length > 0) {
    return allowed[allowed.length - 1]
  }
  return best
}

/**
 * Hardware-aware Frame Generation choices:
 * - RTX 40 (Ada), RTX 50 (Blackwell), Intel Arc, or explicit MFG-Unlocker on DLSS/Auto: off / 2x / 3x / 4x.
 * - RTX 20/30 (XeSS FG), AMD/other/unknown: off / 2x ONLY.
 */
export function allowedFrameGenChoices(
  hw: Hardware | null | undefined,
  frameGenerator: string | undefined,
  useMfgUnlocker: boolean | undefined,
  pipelineFgBackend?: string,
): string[] {
  const arch = hw?.arch ?? 'unknown'
  const backend = effectiveFrameGenBackend(hw, frameGenerator, pipelineFgBackend)
  if (backend === 'fsr' || (backend === 'xess' && arch !== 'arc')) {
    return ['off', '2x']
  }
  if (
    backend === 'dlss' &&
    (arch === 'ada' || arch === 'blackwell' || useMfgUnlocker === true)
  ) {
    return ['off', '2x', '3x', '4x']
  }
  if (arch === 'arc' && backend === 'xess') {
    return ['off', '2x', '3x', '4x']
  }
  return ['off', '2x']
}

export function clampFrameGen(current: string | undefined, allowed: string[]): string {
  const norm = (current ?? '2x').toLowerCase()
  if (allowed.includes(norm)) return norm
  if (allowed.includes('2x') && (norm === '3x' || norm === '4x' || norm === '5x')) return '2x'
  return allowed[0] ?? 'off'
}

export function effectiveFrameGenBackend(
  hw: Hardware | null | undefined,
  frameGenerator: string | undefined,
  pipelineFgBackend?: string,
): string {
  const gen = (frameGenerator ?? 'auto').toLowerCase()
  if (gen === 'dlss_streamline' || gen === 'dlss_ngx') return 'dlss'
  if (gen && gen !== 'auto') return gen
  const pipe = (pipelineFgBackend ?? '').trim().toLowerCase()
  if (pipe && pipe !== 'auto') {
    if (pipe === 'dlss_streamline' || pipe === 'dlss_ngx') return 'dlss'
    if (pipe === 'xess') return 'xess'
    if (pipe === 'fsr') return 'fsr'
  }
  const arch = hw?.arch ?? 'unknown'
  if (arch === 'blackwell' || arch === 'ada') return 'dlss'
  if (arch === 'turing' || arch === 'ampere' || arch === 'arc') return 'xess'
  if (arch === 'rdna2' || arch === 'rdna3' || arch === 'rdna4') return 'fsr'
  return 'xess'
}

export function frameGenBackendLabel(backend: string): string {
  switch (backend.toLowerCase()) {
    case 'dlss':
    case 'dlss_streamline':
    case 'dlss_ngx':
      return 'DLSS FG'
    case 'xess':
      return 'XeSS FG'
    case 'fsr':
      return 'FSR FG'
    case 'mvfg':
      return 'MVFG'
    case 'ditto':
      return 'DittoSR'
    case 'skodar':
      return 'Skodar FG'
    case 'off':
      return 'Off'
    default:
      return backend.toUpperCase()
  }
}

export function frameGenLabel(
  fg: string,
  hw: Hardware | null | undefined,
  frameGenerator: string | undefined,
  isAr: boolean,
  pipelineFgBackend?: string,
): string {
  const norm = fg.toLowerCase()
  if (norm === 'off') return isAr ? 'إيقاف' : 'Off'
  const backend = effectiveFrameGenBackend(hw, frameGenerator, pipelineFgBackend)
  const mult = norm.toUpperCase()
  if (backend === 'dlss' && (norm === '3x' || norm === '4x')) {
    return `${mult} (DLSS MFG)`
  }
  return `${mult} (${frameGenBackendLabel(backend)})`
}

export function hardwareSummaryPill(
  hw: Hardware | null | undefined,
  frameGenerator: string | undefined,
  useMfgUnlocker: boolean | undefined,
  pipelineFgBackend?: string,
): string {
  const gpuShort = hw?.gpu
    ? hw.gpu.replace(/^NVIDIA\s+GeForce\s+/i, '').replace(/^AMD\s+Radeon\s+/i, '').trim()
    : 'GPU'
  const allowedFg = allowedFrameGenChoices(hw, frameGenerator, useMfgUnlocker, pipelineFgBackend)
  const maxFg = allowedFg[allowedFg.length - 1]?.toUpperCase() ?? '2X'
  const backend = frameGenBackendLabel(effectiveFrameGenBackend(hw, frameGenerator, pipelineFgBackend))
  return `${gpuShort} · ${backend} (Max ${maxFg}) · ${monitorMaxLabel(hw)} Max`
}

