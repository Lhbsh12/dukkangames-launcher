import { invoke } from '@tauri-apps/api/core'
import { getLang, tText } from '../i18n/index'
import type { PreflightCheckItem, PreflightReport } from '../types'

type Tier = 'ok' | 'good' | 'tight' | 'bad'

const TIER_CLASS: Record<Tier, string> = {
  ok: 'is-ok',
  good: 'is-ok',
  tight: 'is-warn',
  bad: 'is-danger',
}

function esc(value: string): string {
  return value.replace(/[&<>"']/g, (ch) => {
    switch (ch) {
      case '&':
        return '&amp;'
      case '<':
        return '&lt;'
      case '>':
        return '&gt;'
      case '"':
        return '&quot;'
      default:
        return '&#39;'
    }
  })
}

function formatBidiTokens(value: string): string {
  return esc(value).replace(
    /&(?:amp|lt|gt|quot|#39);|([A-Za-z0-9][A-Za-z0-9+.\-:_/\\()%]*(?:[ \t]+[A-Za-z0-9+.\-:_/\\()%]+)*)/g,
    (match, token?: string) => {
      if (!token) return match
      const trimmed = token.trim()
      if (!/[A-Za-z%\\]/.test(trimmed)) return match
      return `<bdi dir="ltr" class="ltr-isolate">${trimmed}</bdi>`
    },
  )
}

function fmtSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let val = bytes
  let idx = 0
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024
    idx += 1
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`
}

function getGameDir(config: unknown): string {
  if (!config || typeof config !== 'object' || !('paths' in config)) return ''
  const paths = config.paths
  if (!paths || typeof paths !== 'object' || !('gameDir' in paths)) return ''
  return typeof paths.gameDir === 'string' ? paths.gameDir : ''
}

function deriveTier(report: PreflightReport): Tier {
  const rank: Record<Tier, number> = { ok: 0, good: 1, tight: 2, bad: 3 }
  let worst: Tier = report.canProceed ? 'ok' : 'bad'
  for (const c of report.checks) {
    const hay = `${c.titleEn} ${c.detailEn}`.toLowerCase()
    let itemTier: Tier = c.level === 'red' ? 'bad' : c.level === 'yellow' ? 'tight' : 'ok'
    if (hay.includes('(good)')) itemTier = 'good'
    else if (hay.includes('(tight)')) itemTier = 'tight'
    else if (hay.includes('(bad)')) itemTier = 'bad'
    if (rank[itemTier] > rank[worst]) worst = itemTier
  }
  return worst
}

function findCheck(checks: PreflightCheckItem[], ids: string[], pattern: RegExp): PreflightCheckItem | undefined {
  return checks.find((c) => ids.includes(c.id)) ?? checks.find((c) => pattern.test(`${c.id} ${c.titleEn}`))
}

function levelPill(level: PreflightCheckItem['level'] | undefined): string {
  if (level === 'green') return 'is-ok'
  if (level === 'yellow') return 'is-warn'
  if (level === 'red') return 'is-danger'
  return ''
}

export function mountPreflightView(container: HTMLElement, _ctx?: { config?: unknown }): void {
  const isAr = getLang() === 'ar'
  const targetDir = getGameDir(_ctx?.config)

  let busy = false
  let report: PreflightReport | null = null
  let errorMsg = ''
  let largePagesMsg = ''
  let largePagesErr = ''

  const renderCheckRow = (label: string, item: PreflightCheckItem | undefined, fallback: string): string => {
    const title = item ? (isAr ? item.titleAr : item.titleEn) : fallback
    const detail = item ? (isAr ? item.detailAr : item.detailEn) : ''
    const statusText = item ? item.level.toUpperCase() : 'INFO'
    const formatText = (v: string) => (isAr ? formatBidiTokens(v) : esc(v))
    return `
      <div class="diag-kv">
        <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
          <span class="diag-k">${formatText(label)}</span>
          <span class="status-pill ${levelPill(item?.level)}">${esc(statusText)}</span>
        </div>
        <span class="diag-v">${formatText(title)}</span>
        ${detail ? `<span class="card-desc">${formatText(detail)}</span>` : ''}
      </div>
    `
  }

  const render = () => {
    const tier: Tier | null = report ? deriveTier(report) : null
    const checks = report?.checks ?? []
    const cpuCheck = findCheck(checks, ['cpu', 'cpuid', 'x86_64_v3'], /x86-64-v3|cpuid/i)
    const vramCheck = findCheck(checks, ['vram', 'gpu_vram'], /dedicatedvideomemory|vram/i)
    const commitCheck = findCheck(checks, ['commit_limit'], /commit limit|pagefile/i)
    const hvciCheck = findCheck(checks, ['hvci', 'vbs'], /hvci|vbs|memory integrity/i)
    const powerCheck = findCheck(checks, ['power_saver', 'power_plan'], /power saver/i)
    const largePagesCheck = findCheck(checks, ['large_pages'], /large pages/i)

    const tierLabel = tier ? tier.toUpperCase() : isAr ? 'غير مفحوص' : 'PENDING'
    const tierClass = tier ? TIER_CLASS[tier] : ''

    container.innerHTML = `
      <section class="card">
        <div class="card-head">
          <div>
            <h2 class="card-title">${esc(tText('preflight.title'))}</h2>
            <p class="card-desc">${esc(tText('preflight.subtitle'))}</p>
          </div>
          <div style="display:flex;align-items:center;gap:8px;">
            <span class="status-pill ${tierClass}">${esc(tierLabel)}</span>
            <button type="button" class="btn btn-sm" id="pfRecheck" ${busy ? 'disabled' : ''}>${esc(tText('preflight.recheck'))}</button>
          </div>
        </div>

        ${errorMsg ? `<p class="card-desc" style="color:var(--danger);"><bdi dir="ltr" class="ltr-isolate">${esc(errorMsg)}</bdi></p>` : ''}

        ${
          report
            ? `<div class="diag-kv-list">
                <div class="diag-kv">
                  <span class="diag-k">${isAr ? 'النظام' : 'OS'}</span>
                  <span class="diag-v"><bdi dir="ltr" class="ltr-isolate">${esc(report.osSummary)}</bdi></span>
                </div>
                <div class="diag-kv">
                  <span class="diag-k">${isAr ? 'كرت الشاشة' : 'GPU'}</span>
                  <span class="diag-v"><bdi dir="ltr" class="ltr-isolate">${esc(report.gpuSummary)}</bdi></span>
                </div>
                <div class="diag-kv">
                  <span class="diag-k">${isAr ? 'نظام الملفات' : 'Filesystem'}</span>
                  <span class="diag-v"><bdi dir="ltr" class="ltr-isolate">${esc(report.filesystem)}</bdi></span>
                </div>
                <div class="diag-kv">
                  <span class="diag-k">${esc(tText('preflight.availableSpace', { free: '__DKN_FREE_TOKEN__' })).replace('__DKN_FREE_TOKEN__', `<bdi dir="ltr" class="ltr-isolate">${esc(fmtSize(report.availableBytes))}</bdi>`)}</span>
                  <span class="diag-v"><bdi dir="ltr" class="ltr-isolate">${esc(fmtSize(report.requiredBytes))}</bdi></span>
                </div>
              </div>

              <div class="diag-kv-list">
                ${renderCheckRow('x86-64-v3 CPUID', cpuCheck, isAr ? 'لم يتم الإبلاغ عن حالة المعالج' : 'No CPUID check reported')}
                ${renderCheckRow('DXGI DedicatedVideoMemory', vramCheck, isAr ? 'ذاكرة الكرت غير مؤكدة' : 'DedicatedVideoMemory unconfirmed')}
                ${renderCheckRow('Total Commit Limit (RAM + Pagefile)', commitCheck, isAr ? 'غير متاح' : 'Unavailable')}
                ${renderCheckRow(isAr ? 'تكامل الذاكرة HVCI/VBS' : 'HVCI/VBS Advisory', hvciCheck, isAr ? 'لا توجد ملاحظات' : 'No advisory')}
                ${renderCheckRow(isAr ? 'خطة الطاقة Windows Power Saver' : 'Windows Power Saver Advisory', powerCheck, isAr ? 'لا توجد ملاحظات' : 'No advisory')}
              </div>

              <div class="diag-kv" style="flex-direction:row;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;">
                <div style="display:flex;flex-direction:column;gap:2px;min-width:0;">
                  <span class="diag-k">${isAr ? formatBidiTokens('تحسين الذاكرة (> 16 GB RAM)') : 'Memory Optimization (> 16 GB RAM)'}</span>
                  <span class="card-desc">${
                    largePagesCheck
                      ? isAr
                        ? formatBidiTokens(largePagesCheck.detailAr)
                        : esc(largePagesCheck.detailEn)
                      : isAr
                        ? formatBidiTokens('تمكين صفحات 2 MB الكبيرة بصلاحيات المسؤول لتقليل التقطيع في الذاكرة.')
                        : 'Grant Lock Pages in Memory so 2 MB large pages can be used on > 16 GB RAM systems.'
                  }</span>
                </div>
                <button type="button" class="btn btn-primary btn-sm" id="pfLargePages" ${busy ? 'disabled' : ''}>
                  ${isAr ? formatBidiTokens('تمكين صفحات 2 MB الكبيرة (Admin)') : 'Enable 2 MB Large Pages (Admin)'}
                </button>
              </div>
              ${largePagesMsg ? `<p class="card-desc" style="color:var(--ok);">${isAr ? formatBidiTokens(largePagesMsg) : `<bdi dir="ltr" class="ltr-isolate">${esc(largePagesMsg)}</bdi>`}</p>` : ''}
              ${largePagesErr ? `<p class="card-desc" style="color:var(--danger);"><bdi dir="ltr" class="ltr-isolate">${esc(largePagesErr)}</bdi></p>` : ''}

              ${
                checks.length > 0
                  ? `<div style="display:flex;flex-direction:column;gap:6px;">
                      ${checks
                        .map(
                          (c) => `
                            <div class="diag-kv" style="flex-direction:row;align-items:center;justify-content:space-between;gap:10px;">
                              <div style="display:flex;flex-direction:column;gap:2px;min-width:0;">
                                <span class="diag-v">${isAr ? formatBidiTokens(c.titleAr) : esc(c.titleEn)}</span>
                                <span class="card-desc">${isAr ? formatBidiTokens(c.detailAr) : esc(c.detailEn)}</span>
                              </div>
                              <span class="status-pill ${levelPill(c.level)}">${esc(c.level.toUpperCase())}</span>
                            </div>`,
                        )
                        .join('')}
                    </div>`
                  : ''
              }`
            : `<p class="card-desc">${busy ? (isAr ? 'جارٍ فحص الجهاز…' : 'Running preflight checks…') : isAr ? 'اضغط إعادة الفحص للبدء.' : 'Press Re-check to start.'}</p>`
        }
      </section>
    `

    container.querySelector('#pfRecheck')?.addEventListener('click', () => {
      void runCheck()
    })
    container.querySelector('#pfLargePages')?.addEventListener('click', () => {
      void enableLargePages()
    })
  }

  const runCheck = async () => {
    busy = true
    errorMsg = ''
    render()
    const payload = targetDir ? { targetDir } : undefined
    const commands = ['run_preflight', 'run_preflight_checks']
    let lastErr: unknown = null
    for (const cmd of commands) {
      try {
        report = await invoke<PreflightReport>(cmd, payload)
        lastErr = null
        break
      } catch (err) {
        lastErr = err
      }
    }
    if (lastErr !== null) {
      report = null
      errorMsg = lastErr instanceof Error ? lastErr.message : String(lastErr)
    }
    busy = false
    render()
  }

  const enableLargePages = async () => {
    busy = true
    largePagesMsg = ''
    largePagesErr = ''
    render()
    try {
      const res = await invoke<unknown>('preflight_enable_large_pages')
      largePagesMsg = typeof res === 'string' && res ? res : isAr ? 'تم تطبيق الإعداد بنجاح.' : '2 MB large pages enabled.'
    } catch (err) {
      largePagesErr = err instanceof Error ? err.message : String(err)
    } finally {
      busy = false
      render()
    }
  }

  render()
  void runCheck()
}
