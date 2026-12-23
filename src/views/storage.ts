import { invoke } from '@tauri-apps/api/core'
import { getLang, tText } from '../i18n/index'
import type { CleanupResult, StorageScanResult } from '../types'

interface ScanItem {
  id: string
  path: string
  label: string
  bytes: number
  rollbackProtected: boolean
}

interface RawScan extends Partial<StorageScanResult> {
  items?: Array<{
    id: string
    path: string
    bytes: number
    kind?: string
    rollbackProtected?: boolean
  }>
  totalReclaimableBytes?: number
  showBanner?: boolean
}

interface RawClean extends Partial<CleanupResult> {
  deletedIds?: string[]
  reclaimedBytes?: number
  skippedRollbackProtected?: number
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

function getInstallDir(config: unknown): string {
  if (!config || typeof config !== 'object' || !('paths' in config)) return ''
  const paths = config.paths
  if (!paths || typeof paths !== 'object' || !('gameDir' in paths)) return ''
  return typeof paths.gameDir === 'string' ? paths.gameDir : ''
}

function normalizeItems(raw: RawScan, isAr: boolean): ScanItem[] {
  if (Array.isArray(raw.items)) {
    return raw.items.map((item) => ({
      id: item.id,
      path: item.path,
      label: item.kind ?? item.id,
      bytes: item.bytes,
      rollbackProtected: Boolean(item.rollbackProtected),
    }))
  }
  if (Array.isArray(raw.categories)) {
    return raw.categories
      .filter((cat) => cat.removable)
      .map((cat) => ({
        id: cat.id,
        path: cat.path,
        label: isAr ? cat.labelAr : cat.labelEn,
        bytes: cat.bytes,
        rollbackProtected: false,
      }))
  }
  return []
}

export function mountStorageView(container: HTMLElement, _ctx?: { config?: unknown }): void {
  const isAr = getLang() === 'ar'
  const installDir = getInstallDir(_ctx?.config)

  let busy = false
  let scan: RawScan | null = null
  let items: ScanItem[] = []
  let includeRollbackProtected = false
  const selectedIds = new Set<string>()
  let statusMsg = ''
  let errorMsg = ''

  const render = () => {
    const showBanner = scan?.showBanner === true
    const totalReclaimable =
      typeof scan?.totalReclaimableBytes === 'number'
        ? scan.totalReclaimableBytes
        : items.reduce((sum, i) => sum + (i.rollbackProtected && !includeRollbackProtected ? 0 : i.bytes), 0)

    const eligibleCount = items.filter(
      (i) => selectedIds.has(i.id) && (includeRollbackProtected || !i.rollbackProtected),
    ).length

    container.innerHTML = `
      <section class="card">
        <div class="card-head">
          <div>
            <h2 class="card-title">${esc(tText('storage.title'))}</h2>
            <p class="card-desc">${esc(tText('storage.subtitle'))}</p>
          </div>
          <div style="display:flex;gap:8px;">
            <button type="button" class="btn btn-sm" id="stScan" ${busy ? 'disabled' : ''}>${esc(tText('storage.scan'))}</button>
            <button type="button" class="btn btn-primary btn-sm" id="stClean" ${busy || eligibleCount === 0 ? 'disabled' : ''}>${esc(tText('storage.cleanSelected'))}</button>
          </div>
        </div>

        ${
          showBanner
            ? `<div class="diag-kv" style="border-color:var(--warn-border);background:var(--warn-soft);">
                <span class="diag-k" style="color:var(--warn);">${isAr ? 'تنظيف بعد الترقية' : 'Post-Upgrade Cleanup Available'}</span>
                <span class="card-desc">${
                  isAr
                    ? `تم العثور على <bdi dir="ltr" class="ltr-isolate">${esc(fmtSize(totalReclaimable))}</bdi> من الملفات المؤقتة والذاكرات القديمة القابلة للاسترداد بأمان.`
                    : `Found <bdi dir="ltr" class="ltr-isolate">${esc(fmtSize(totalReclaimable))}</bdi> in superseded caches and temporary files safe to reclaim.`
                }</span>
              </div>`
            : ''
        }

        <div class="diag-kv" style="border-color:var(--ok-border);background:var(--ok-soft);">
          <span class="diag-k" style="color:var(--ok);">${isAr ? 'ملفات محمية لا تُمس أبداً' : 'Protected — NEVER Touched'}</span>
          <span class="card-desc">${
            isAr
              ? 'ملفات الحفظ و<bdi dir="ltr" class="ltr-isolate">SavesVault</bdi> و<bdi dir="ltr" class="ltr-isolate">bindings.ini</bdi> / <bdi dir="ltr" class="ltr-isolate">controls.ini</bdi> و<bdi dir="ltr" class="ltr-isolate">activation-receipt.json</bdi> والذاكرة النشطة <bdi dir="ltr" class="ltr-isolate">cache-v08</bdi> لا يتم تعديلها أو حذفها أبداً.'
              : 'Saves, <bdi dir="ltr" class="ltr-isolate">SavesVault</bdi>, <bdi dir="ltr" class="ltr-isolate">bindings.ini</bdi>/<bdi dir="ltr" class="ltr-isolate">controls.ini</bdi>, <bdi dir="ltr" class="ltr-isolate">activation-receipt.json</bdi>, and active <bdi dir="ltr" class="ltr-isolate">cache-v08</bdi> are NEVER touched.'
          }</span>
        </div>

        <label style="display:flex;align-items:center;gap:8px;font-size:12.5px;color:var(--fg-muted);cursor:pointer;">
          <input type="checkbox" id="stIncludeRb" ${includeRollbackProtected ? 'checked' : ''} ${busy ? 'disabled' : ''} />
          <span>${isAr ? 'تضمين ذاكرات التراجع المحمية (غير محدد افتراضياً)' : 'Include rollback-protected caches (unchecked by default)'}</span>
        </label>

        ${errorMsg ? `<p class="card-desc" style="color:var(--danger);"><bdi dir="ltr" class="ltr-isolate">${esc(errorMsg)}</bdi></p>` : ''}
        ${statusMsg ? `<p class="card-desc" style="color:var(--ok);">${esc(statusMsg)}</p>` : ''}

        ${
          items.length === 0
            ? `<p class="card-desc">${busy ? (isAr ? 'جارٍ فحص التخزين…' : 'Scanning storage…') : esc(tText('storage.noCategories'))}</p>`
            : `<div style="display:flex;flex-direction:column;gap:8px;">
                ${items
                  .map((item) => {
                    const locked = item.rollbackProtected && !includeRollbackProtected
                    const checked = selectedIds.has(item.id) && !locked
                    return `
                      <label class="diag-kv" style="display:flex;flex-direction:row;align-items:center;justify-content:space-between;gap:12px;cursor:${locked ? 'not-allowed' : 'pointer'};opacity:${locked ? '0.72' : '1'};">
                        <div style="display:flex;align-items:center;gap:10px;min-width:0;">
                          <input type="checkbox" data-item-id="${esc(item.id)}" ${checked ? 'checked' : ''} ${locked || busy ? 'disabled' : ''} />
                          <div style="display:flex;flex-direction:column;gap:2px;min-width:0;">
                            <span class="diag-v"><bdi dir="ltr" class="ltr-isolate">${esc(item.path)}</bdi></span>
                            <span class="card-desc">${esc(item.label)}</span>
                          </div>
                        </div>
                        <div style="display:flex;align-items:center;gap:8px;flex:none;">
                          ${
                            item.rollbackProtected
                              ? `<span class="status-pill is-warn">${isAr ? 'محمي للتراجع' : 'Rollback Protected'}</span>`
                              : `<span class="status-pill is-ok">${esc(tText('storage.removable'))}</span>`
                          }
                          <span class="diag-v"><bdi dir="ltr" class="ltr-isolate">${esc(fmtSize(item.bytes))}</bdi></span>
                        </div>
                      </label>`
                  })
                  .join('')}
              </div>`
        }
      </section>
    `

    container.querySelector('#stScan')?.addEventListener('click', () => {
      void runScan()
    })
    container.querySelector('#stClean')?.addEventListener('click', () => {
      void runClean()
    })
    container.querySelector<HTMLInputElement>('#stIncludeRb')?.addEventListener('change', (ev) => {
      const target = ev.currentTarget
      includeRollbackProtected = target instanceof HTMLInputElement ? target.checked : false
      if (!includeRollbackProtected) {
        for (const item of items) {
          if (item.rollbackProtected) selectedIds.delete(item.id)
        }
      }
      render()
    })
    container.querySelectorAll<HTMLInputElement>('input[data-item-id]').forEach((el) => {
      el.addEventListener('change', () => {
        const id = el.dataset.itemId
        if (!id) return
        if (el.checked) selectedIds.add(id)
        else selectedIds.delete(id)
        render()
      })
    })
  }

  const runScan = async () => {
    busy = true
    errorMsg = ''
    statusMsg = ''
    render()
    try {
      scan = await invoke<RawScan>('storage_scan', installDir ? { portDir: installDir } : undefined)
      items = normalizeItems(scan ?? {}, isAr)
      selectedIds.clear()
      for (const item of items) {
        if (!item.rollbackProtected) selectedIds.add(item.id)
      }
    } catch (err) {
      scan = null
      items = []
      errorMsg = err instanceof Error ? err.message : String(err)
    } finally {
      busy = false
      render()
    }
  }

  const runClean = async () => {
    const ids = items
      .filter((i) => selectedIds.has(i.id) && (includeRollbackProtected || !i.rollbackProtected))
      .map((i) => i.id)
    if (ids.length === 0) return

    busy = true
    errorMsg = ''
    statusMsg = ''
    render()
    try {
      const res = await invoke<RawClean>('storage_clean', {
        request: { ids, includeRollbackProtected },
      })
      const freed = res.reclaimedBytes ?? res.freedBytes ?? 0
      const count = res.deletedIds?.length ?? res.removedCount ?? ids.length
      statusMsg = tText('storage.cleaned', { size: fmtSize(freed), count })
      if (Array.isArray(res.errors) && res.errors.length > 0) {
        errorMsg = res.errors.join(' | ')
      }
      await runScan()
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err)
      busy = false
      render()
    }
  }

  render()
  void runScan()
}
