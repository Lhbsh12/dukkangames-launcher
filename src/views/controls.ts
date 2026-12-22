import { invoke } from '@tauri-apps/api/core'
import { keybindGroups } from '../controls'
import { getLang } from '../i18n/index'
import type { AutoCenterMode, Bindings, BindingsPayload, Config, InputMode, LmbStateDto, LmbValuePatch, ShellViewContext, SprintMode } from '../types'

const esc = (v: string): string =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

const ICON_KB = `<svg viewBox="0 0 24 24" width="26" height="26" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="6" width="20" height="12" rx="2.5"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"/></svg>`
const ICON_PS = `<svg viewBox="0 0 24 24" width="26" height="26" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6.5 9.5h11a4 4 0 0 1 3.8 5.2l-.7 2.4a2.2 2.2 0 0 1-3.7.8L15 16H9l-1.9 1.9a2.2 2.2 0 0 1-3.7-.8l-.7-2.4A4 4 0 0 1 6.5 9.5Z"/><path d="M8 12.7h2M9 11.7v2M15.3 12.3h.01M16.7 13.7h.01"/></svg>`
const ICON_XBOX = `<svg viewBox="0 0 24 24" width="26" height="26" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M7.5 6.8c2.1 1.4 3.6 3 4.5 5.2.9-2.2 2.4-3.8 4.5-5.2M6.8 16.8c1.7-2.2 3.5-3.8 5.2-4.8 1.7 1 3.5 2.6 5.2 4.8"/></svg>`

/** Exact single-key actions matching `src-tauri/src/bindings.rs`. */
const SINGLE_KEY_ACTIONS = new Set([
  'Headlights',
  'QuickThrow',
  'SwitchShoulder',
  'Dive',
  'VehicleAim',
  'Horn',
  'Handbrake',
  'AircraftYawLeft',
  'AircraftYawRight',
  'AircraftGear',
  'RightStickMouse',
])

const GROUP_AR: Record<string, string> = {
  'Native PC Actions': 'إجراءات الحاسوب المباشرة',
  'Vehicles & Aircraft': 'المركبات والطائرات',
  'Movement & Sprint': 'الحركة والجري',
  'Combat & Actions': 'القتال والتفاعل',
  'Menus & D-Pad': 'القوائم والأسهم',
  'Minigame Right-Stick Controls': 'عصا التحكم اليمنى (الألعاب المصغرة)',
}

const ACTION_AR: Record<string, { label: string; desc: string }> = {
  Headlights: { label: 'أضواء السيارة', desc: 'تشغيل أو إطفاء المصابيح الأمامية.' },
  QuickThrow: { label: 'رمي سريع / تفجير', desc: 'رمي القنابل أو تفجير المتفجرات أثناء التصويب.' },
  SwitchShoulder: { label: 'تبديل كتف الكاميرا', desc: 'تغيير جهة الكاميرا أثناء التصويب.' },
  Dive: { label: 'الغوص تحت الماء', desc: 'النزول تحت الماء أثناء السباحة.' },
  VehicleAim: { label: 'التصويب من داخل المركبة', desc: 'التصويب بالماوس أثناء القيادة بدون فرملة.' },
  Focus: { label: 'التركيز / القدرة الخاصة', desc: 'تفعيل القدرة الخاصة بزر واحد.' },
  Horn: { label: 'بوق السيارة', desc: 'إصدار صوت البوق أثناء القيادة.' },
  Handbrake: { label: 'فرامل اليد', desc: 'فرامل اليد للانجراف والتوقف السريع.' },
  AircraftYawLeft: { label: 'دوران الطائرة يساراً', desc: 'توجيه ذيل الطائرة لليسار.' },
  AircraftYawRight: { label: 'دوران الطائرة يميناً', desc: 'توجيه ذيل الطائرة لليمين.' },
  AircraftPitchForward: { label: 'خفض مقدمة الطائرة', desc: 'الميل للأمام أثناء الطيران.' },
  AircraftPitchBack: { label: 'رفع مقدمة الطائرة', desc: 'الميل للخلف أثناء الطيران.' },
  AircraftGear: { label: 'عجلات الهبوط', desc: 'إنزال أو سحب عجلات الطائرة.' },
  MoveUp: { label: 'التقدم / زيادة السرعة', desc: 'المشي للأمام أو التسارع في المركبة.' },
  MoveDown: { label: 'الرجوع / الفرامل', desc: 'المشي للخلف أو الفرملة والرجوع.' },
  MoveLeft: { label: 'التحرك يساراً / الانعطاف', desc: 'التحرك أو التوجيه لليسار.' },
  MoveRight: { label: 'التحرك يميناً / الانعطاف', desc: 'التحرك أو التوجيه لليمين.' },
  Sprint: { label: 'زر جري تلقائي إضافي', desc: 'اختياري (زر Shift يعمل للجري تلقائياً).' },
  RT: { label: 'إطلاق النار / الهجوم', desc: 'الزناد الأساسي لإطلاق النار أو الهجوم.' },
  LT: { label: 'التصويب / التباطؤ', desc: 'التصويب سيراً أو التباطؤ داخل المركبة.' },
  A: { label: 'الجري / التأكيد', desc: 'Shift للجري (أسلوب GTA الكلاسيكي) و Enter للتأكيد في القوائم.' },
  B: { label: 'إعادة التلقيم / إلغاء / ضرب', desc: 'إعادة تعبئة السلاح، الضرب القريب، أو الرجوع.' },
  X: { label: 'القفز / التسلق', desc: 'القفز أو التسلق أو قفز القارب.' },
  Y: { label: 'ركوب / نزول من المركبة', desc: 'دخول أو مغادرة السيارات والمركبات.' },
  LB: { label: 'عجلة الأسلحة', desc: 'اضغط باستمرار لاختيار السلاح بالماوس.' },
  RB: { label: 'الاحتماء / إطلاق من السيارة', desc: 'الاحتماء سيراً أو إطلاق النار أثناء القيادة.' },
  LS: { label: 'الانحناء / البوق / العجلات', desc: 'الانحناء سيراً أو البوق في السيارة.' },
  RS: { label: 'النظر للخلف', desc: 'رؤية الخلف سيراً أو أثناء القيادة.' },
  Menu: { label: 'قائمة الإيقاف والخريطة', desc: 'فتح القائمة الرئيسية والخريطة.' },
  View: { label: 'تغيير زاوية الكاميرا', desc: 'التبديل بين مسافات الكاميرا والمنظور الأول.' },
  DpadUp: { label: 'أعلى / الهاتف', desc: 'فتح الهاتف أو التنقل للأعلى.' },
  DpadDown: { label: 'أسفل / الشخصيات', desc: 'عجلة الشخصيات أو تكبير الخريطة.' },
  DpadLeft: { label: 'يسار / الراديو', desc: 'إجراء يسار أو تغيير محطة الراديو.' },
  DpadRight: { label: 'تفاعل / يمين', desc: 'التفاعل السياقي وقائمة الشريك.' },
  RightStickMouse: { label: 'تحريك العصا اليمنى بالماوس', desc: 'اضغط باستمرار في الألعاب المصغرة (الأقفال / الأسلاك).' },
  LookUp: { label: 'العصا اليمنى أعلى', desc: 'بديل لوحة المفاتيح للأعلى.' },
  LookDown: { label: 'العصا اليمنى أسفل', desc: 'بديل لوحة المفاتيح للأسفل.' },
  LookLeft: { label: 'العصا اليمنى يسار', desc: 'بديل لوحة المفاتيح لليسار.' },
  LookRight: { label: 'العصا اليمنى يمين', desc: 'بديل لوحة المفاتيح لليمين.' },
}

const KEY_LABELS_EN: Record<string, string> = {
  Mouse1: 'Left Click',
  Mouse2: 'Right Click',
  Mouse3: 'Middle Click',
  Mouse4: 'Mouse 4',
  Mouse5: 'Mouse 5',
  WheelUp: 'Scroll Up',
  WheelDown: 'Scroll Down',
  Esc: 'Esc',
  Space: 'Space',
  Enter: 'Enter',
  Backspace: 'Backspace',
  Tab: 'Tab',
  CapsLock: 'Caps Lock',
  Shift: 'Shift',
  LShift: 'Left Shift',
  RShift: 'Right Shift',
  Ctrl: 'Ctrl',
  LCtrl: 'Left Ctrl',
  RCtrl: 'Right Ctrl',
  Alt: 'Alt',
  LAlt: 'Left Alt',
  RAlt: 'Right Alt',
  Up: 'Arrow ↑',
  Down: 'Arrow ↓',
  Left: 'Arrow ←',
  Right: 'Arrow →',
}

const KEY_LABELS_AR: Record<string, string> = {
  Mouse1: 'زر الماوس الأيسر',
  Mouse2: 'زر الماوس الأيمن',
  Mouse3: 'زر العجلة',
  Mouse4: 'ماوس 4',
  Mouse5: 'ماوس 5',
  WheelUp: 'تدوير لأعلى',
  WheelDown: 'تدوير لأسفل',
  Space: 'مسافة',
  Enter: 'Enter',
  Backspace: 'مسح للخلف',
  Up: 'سهم ↑',
  Down: 'سهم ↓',
  Left: 'سهم ←',
  Right: 'سهم →',
}

function prettyKey(token: string, isAr: boolean): string {
  if (isAr && KEY_LABELS_AR[token]) return KEY_LABELS_AR[token]
  return KEY_LABELS_EN[token] ?? token
}

function keyEventToToken(ev: KeyboardEvent): string | null {
  const code = ev.code
  const key = ev.key
  if (key === 'Escape') return '__CANCEL__'
  if (code.startsWith('Key') && code.length === 4) return code.slice(3).toUpperCase()
  if (code.startsWith('Digit') && code.length === 6) return code.slice(5)
  if (code.startsWith('Numpad') && code.length === 7 && /\d/.test(code[6])) return `Num${code[6]}`
  if (/^F([1-9]|1[0-2])$/.test(key)) return key
  switch (code) {
    case 'ShiftLeft':
    case 'ShiftRight':
      return 'Shift'
    case 'ControlLeft':
    case 'ControlRight':
      return 'Ctrl'
    case 'AltLeft':
    case 'AltRight':
      return 'Alt'
    case 'Space':
      return 'Space'
    case 'Enter':
    case 'NumpadEnter':
      return 'Enter'
    case 'Backspace':
      return 'Backspace'
    case 'Tab':
      return 'Tab'
    case 'CapsLock':
      return 'CapsLock'
    case 'ArrowUp':
      return 'Up'
    case 'ArrowDown':
      return 'Down'
    case 'ArrowLeft':
      return 'Left'
    case 'ArrowRight':
      return 'Right'
    case 'PageUp':
      return 'PageUp'
    case 'PageDown':
      return 'PageDown'
    case 'Home':
      return 'Home'
    case 'End':
      return 'End'
    case 'Insert':
      return 'Insert'
    case 'Delete':
      return 'Delete'
    default:
      if (key.length === 1 && /[a-zA-Z0-9]/.test(key)) return key.toUpperCase()
      return null
  }
}

function mouseButtonToToken(btn: number): string | null {
  switch (btn) {
    case 0:
      return 'Mouse1'
    case 1:
      return 'Mouse3'
    case 2:
      return 'Mouse2'
    case 3:
      return 'Mouse4'
    case 4:
      return 'Mouse5'
    default:
      return null
  }
}

function ensureControlsStyles(): void {
  if (document.getElementById('ctl-overhaul-styles')) return
  const style = document.createElement('style')
  style.id = 'ctl-overhaul-styles'
  style.textContent = `
    .ctl-key-row {
      display: grid;
      grid-template-columns: minmax(0, 1fr) auto;
      gap: 12px;
      align-items: center;
      padding: 10px 12px;
      border-radius: 10px;
      border: 1px solid rgba(255,255,255,0.08);
      background: rgba(255,255,255,0.035);
    }
    .ctl-key-row:hover {
      background: rgba(255,255,255,0.06);
      border-color: rgba(255,255,255,0.16);
    }
    .ctl-key-pills {
      display: flex;
      align-items: center;
      gap: 6px;
      flex-wrap: wrap;
      justify-content: flex-end;
    }
    .ctl-cap {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      padding: 4px 10px;
      border-radius: 8px;
      background: rgba(8,12,26,0.9);
      border: 1px solid rgba(255,255,255,0.18);
      border-bottom-width: 2px;
      color: #f8fafc;
      font-size: 12px;
      font-weight: 700;
      cursor: pointer;
    }
    .ctl-cap:hover { border-color: #ff4d94; color: #fff; }
    .ctl-cap.is-listening {
      border-color: #38bdf8;
      background: rgba(56,189,248,0.18);
      color: #e0f2fe;
      animation: ctl-pulse 900ms ease-in-out infinite;
    }
    .ctl-cap-x {
      border: 0;
      background: transparent;
      color: #94a3b8;
      font-size: 13px;
      line-height: 1;
      padding: 0 2px;
      cursor: pointer;
    }
    .ctl-cap-x:hover { color: #fda4af; }
    .ctl-pad-ref {
      display: inline-flex;
      align-items: center;
      padding: 1px 6px;
      border-radius: 5px;
      background: rgba(148,163,184,0.14);
      border: 1px solid rgba(148,163,184,0.22);
      color: #94a3b8;
      font-size: 10px;
      font-weight: 700;
    }
    .ctl-group details {
      border-radius: 12px;
      border: 1px solid rgba(255,255,255,0.09);
      background: rgba(8,12,26,0.48);
      overflow: hidden;
    }
    .ctl-group summary {
      padding: 11px 14px;
      cursor: pointer;
      font-weight: 800;
      font-size: 13.5px;
      display: flex;
      align-items: center;
      justify-content: space-between;
      user-select: none;
    }
    .ctl-group summary:hover { background: rgba(255,255,255,0.04); }
    .ctl-group-body {
      padding: 0 12px 12px;
      display: flex;
      flex-direction: column;
      gap: 7px;
    }
    @keyframes ctl-pulse {
      0%, 100% { opacity: 1; }
      50% { opacity: 0.65; }
    }
  `
  document.head.appendChild(style)
}

export function mountControlsView(container: HTMLElement, ctx: ShellViewContext): () => void {
  ensureControlsStyles()

  let disposed = false
  let payload: BindingsPayload | null = null
  let draft: Bindings | null = null
  let dirty = false
  let busy = false
  let statusMsg = ''
  let errorMsg = ''
  let search = ''
  let showKbEditor = (ctx.config.launch.inputMode ?? 'mnk') === 'mnk'
  let resetConfirm = false
  let listening: { action: string; slotIndex: number } | null = null

  const strengthStrToInt = (raw?: string): number => {
    const trimmed = raw?.trim() ?? ''
    if (trimmed !== '' && /^\d+$/.test(trimmed)) {
      return Math.max(0, Math.min(100, Number.parseInt(trimmed, 10)))
    }
    switch (trimmed.toLowerCase()) {
      case 'off':
        return 0
      case 'weak':
        return 35
      case 'medium':
        return 70
      case 'strong':
      default:
        return 100
    }
  }

  const intToStrengthStr = (val: number): string => {
    if (val <= 0) return 'off'
    if (val <= 45) return 'weak'
    if (val <= 80) return 'medium'
    return 'strong'
  }

  const dsState = {
    dsTriggers: !!ctx.config.launch.dsTriggers,
    dsHaptics: !!ctx.config.launch.dsHaptics,
    dualsenseSpeaker: !!ctx.config.launch.dualsenseSpeaker,
    dsTriggerStrength: strengthStrToInt(ctx.config.launch.dsTriggerStrength),
    dsLightbar: ctx.config.launch.dsLightbar !== 'off',
  }

  const persistDualSensePatches = async (patches: LmbValuePatch[], mirrorLaunch?: Partial<Config['launch']>) => {
    errorMsg = ''
    statusMsg = ''
    if (mirrorLaunch) {
      ctx.setConfig({
        ...ctx.config,
        launch: {
          ...ctx.config.launch,
          ...mirrorLaunch,
        },
      })
    }
    try {
      await invoke('lmb_set_values', { patches })
      if (mirrorLaunch) {
        await ctx.saveConfig()
      }
      statusMsg = getLang() === 'ar' ? 'تم حفظ إعدادات DualSense.' : 'DualSense settings saved.'
    } catch (err) {
      errorMsg = String(err)
    }
    if (!disposed) render()
  }

  const currentMode = (): InputMode => {
    const raw = ctx.config.launch.inputMode
    return raw === 'playstation' || raw === 'xbox' ? raw : 'mnk'
  }

  const stopListening = () => {
    listening = null
    window.removeEventListener('keydown', onCaptureKey, true)
    window.removeEventListener('mousedown', onCaptureMouse, true)
    window.removeEventListener('wheel', onCaptureWheel, true)
    window.removeEventListener('contextmenu', onSuppressContextMenu, true)
    window.removeEventListener('auxclick', onSuppressAuxClick, true)
    window.removeEventListener('blur', onCaptureBlur)
  }

  const onSuppressContextMenu = (ev: MouseEvent) => {
    ev.preventDefault()
    ev.stopPropagation()
  }

  const onSuppressAuxClick = (ev: MouseEvent) => {
    if (ev.button === 3 || ev.button === 4) {
      ev.preventDefault()
      ev.stopPropagation()
    }
  }

  const commitCapturedToken = (token: string) => {
    if (!listening || !draft) return
    const { action, slotIndex } = listening
    stopListening()
    const current = [...(draft.keys[action] ?? [])]
    if (SINGLE_KEY_ACTIONS.has(action)) {
      draft.keys[action] = [token]
    } else if (slotIndex >= 0 && slotIndex < current.length) {
      current[slotIndex] = token
      const seen = new Set<string>()
      draft.keys[action] = current.filter((k) => {
        const low = k.toLowerCase()
        if (seen.has(low)) return false
        seen.add(low)
        return true
      })
    } else if (current.length < 2 && !current.some((k) => k.toLowerCase() === token.toLowerCase())) {
      current.push(token)
      draft.keys[action] = current
    }
    dirty = true
    statusMsg = ''
    errorMsg = ''
    render()
  }

  const onCaptureKey = (ev: KeyboardEvent) => {
    if (!listening) return
    ev.preventDefault()
    ev.stopPropagation()
    const token = keyEventToToken(ev)
    if (token === '__CANCEL__') {
      stopListening()
      render()
      return
    }
    if (token) commitCapturedToken(token)
  }

  const onCaptureMouse = (ev: MouseEvent) => {
    if (!listening) return
    const target = ev.target as HTMLElement | null
    if (target?.closest('[data-cap-cancel]')) return
    const row = container.querySelector<HTMLElement>('.ctl-cap.is-listening')?.closest<HTMLElement>('.ctl-key-row') ?? null
    if (ev.button === 0 && target && (!row || !row.contains(target))) {
      stopListening()
      if (!disposed) render()
      return
    }
    ev.preventDefault()
    ev.stopPropagation()
    if (ev.button === 2) {
      const swallowOnce = (cm: MouseEvent) => {
        cm.preventDefault()
        cm.stopPropagation()
      }
      window.addEventListener('contextmenu', swallowOnce, { capture: true, once: true })
      window.setTimeout(() => {
        window.removeEventListener('contextmenu', swallowOnce, true)
      }, 400)
    }
    const token = mouseButtonToToken(ev.button)
    if (token) commitCapturedToken(token)
  }

  const onCaptureBlur = () => {
    if (!listening) return
    stopListening()
    if (!disposed) render()
  }

  const onCaptureWheel = (ev: WheelEvent) => {
    if (!listening) return
    ev.preventDefault()
    ev.stopPropagation()
    commitCapturedToken(ev.deltaY < 0 ? 'WheelUp' : 'WheelDown')
  }

  const startListening = (action: string, slotIndex: number) => {
    stopListening()
    listening = { action, slotIndex }
    render()
    window.setTimeout(() => {
      if (!listening || disposed) return
      window.addEventListener('keydown', onCaptureKey, true)
      window.addEventListener('mousedown', onCaptureMouse, true)
      window.addEventListener('wheel', onCaptureWheel, { capture: true, passive: false })
      window.addEventListener('contextmenu', onSuppressContextMenu, true)
      window.addEventListener('auxclick', onSuppressAuxClick, true)
      window.addEventListener('blur', onCaptureBlur)
    }, 60)
  }

  const renderKbEditorSection = (isAr: boolean): string => {
    if (!draft) {
      return `<p class="vc-card-sub">${busy ? (isAr ? 'جارٍ التحميل…' : 'Loading bindings…') : (isAr ? 'حدد مجلد اللعبة لعرض وتعديل الأزرار.' : 'Set your game folder to inspect and edit keybinds.')}</p>`
    }
    const q = search.trim().toLowerCase()

    const groupsHtml = keybindGroups
      .map((group, gIdx) => {
        const actions = group.actions.filter((act) => {
          if (!q) return true
          const ar = ACTION_AR[act.key]
          const keys = (draft?.keys[act.key] ?? []).join(' ').toLowerCase()
          return (
            act.label.toLowerCase().includes(q) ||
            act.description.toLowerCase().includes(q) ||
            act.key.toLowerCase().includes(q) ||
            (ar?.label.toLowerCase().includes(q) ?? false) ||
            (ar?.desc.toLowerCase().includes(q) ?? false) ||
            keys.includes(q)
          )
        })
        if (actions.length === 0) return ''
        const title = isAr ? (GROUP_AR[group.title] ?? group.title) : group.title
        const openByDefault = q.length > 0 || (!group.collapsible && gIdx < 4)

        const rows = actions
          .map((act) => {
            const ar = ACTION_AR[act.key]
            const label = isAr ? (ar?.label ?? act.label) : act.label
            const desc = isAr ? (ar?.desc ?? act.description) : act.description
            const bound = draft?.keys[act.key] ?? []
            const isSingle = SINGLE_KEY_ACTIONS.has(act.key)
            const pills = bound
              .map((tok, slot) => {
                const activeCap = listening?.action === act.key && listening?.slotIndex === slot
                return `<span style="display:inline-flex;align-items:center;gap:2px;">
                  <button type="button" class="ctl-cap${activeCap ? ' is-listening' : ''}" data-rebind-action="${esc(act.key)}" data-rebind-slot="${slot}">
                    ${activeCap ? (isAr ? 'اضغط أي زر… (Esc للإلغاء)' : 'Press a key… (Esc cancels)') : bdi(prettyKey(tok, isAr))}
                  </button>
                  <button type="button" class="ctl-cap-x" data-unbind-action="${esc(act.key)}" data-unbind-slot="${slot}" title="${isAr ? 'إزالة' : 'Unbind'}">×</button>
                </span>`
              })
              .join('')
            const canAdd = bound.length === 0 || (!isSingle && bound.length < 2)
            const addActive = listening?.action === act.key && listening?.slotIndex === -1
            const addBtn = canAdd
              ? `<button type="button" class="ctl-cap${addActive ? ' is-listening' : ''}" data-rebind-action="${esc(act.key)}" data-rebind-slot="-1" style="opacity:0.82;">
                  ${addActive ? (isAr ? 'اضغط أي زر…' : 'Press a key…') : (bound.length === 0 ? (isAr ? '+ تعيين زر' : '+ Bind') : (isAr ? '+ بديل' : '+ Add'))}
                </button>`
              : ''

            return `<div class="ctl-key-row">
              <div style="min-width:0;">
                <div style="display:flex;align-items:center;gap:7px;flex-wrap:wrap;">
                  <strong style="font-size:13.5px;">${esc(label)}</strong>
                  <span class="ctl-pad-ref">${bdi(act.pad)}</span>
                </div>
                <div style="font-size:11.5px;color:#94a3b8;margin-top:2px;">${esc(desc)}</div>
              </div>
              <div class="ctl-key-pills">${pills}${addBtn}</div>
            </div>`
          })
          .join('')

        return `<div class="ctl-group"><details${openByDefault ? ' open' : ''}>
          <summary><span>${esc(title)}</span><span class="vc-badge vc-badge-muted">${actions.length}</span></summary>
          <div class="ctl-group-body">${rows}</div>
        </details></div>`
      })
      .join('')

    return `
      <div class="vc-grid-2" style="margin-bottom:12px;">
        <label class="vc-stack" style="gap:4px;font-size:12.5px;">
          <span style="color:var(--vc-fg-subtle);">${isAr ? 'حساسية الفأرة (الكاميرا)' : 'Mouse Sensitivity (Look)'}</span>
          <input type="number" step="0.005" min="0.01" max="5" id="ctlSens" value="${draft.sensitivity}" />
        </label>
        <label class="vc-stack" style="gap:4px;font-size:12.5px;">
          <span style="color:var(--vc-fg-subtle);">${isAr ? 'حساسية التصويب (1:1 Aim)' : '1:1 Aim Sensitivity'}</span>
          <input type="number" step="0.0001" min="0.0001" max="0.05" id="ctlAimSens" value="${draft.aimSensitivity}" />
        </label>
        <label class="vc-stack" style="gap:4px;font-size:12.5px;">
          <span style="color:var(--vc-fg-subtle);">${isAr ? 'نمط الجري' : 'Sprint Mode'}</span>
          <select id="ctlSprint">
            <option value="tap"${draft.sprintMode === 'tap' ? ' selected' : ''}>${isAr ? 'نقر Shift / A (كلاسيكي GTA)' : 'Tap Shift / A (Classic GTA)'}</option>
            <option value="holda"${draft.sprintMode === 'holda' ? ' selected' : ''}>${isAr ? 'ضغط مستمر Shift / A' : 'Hold Shift / A'}</option>
            <option value="click"${draft.sprintMode === 'click' ? ' selected' : ''}>${isAr ? 'ضغط العصا اليسرى (Click LS)' : 'Click Left Stick (LS)'}</option>
            <option value="hold"${draft.sprintMode === 'hold' ? ' selected' : ''}>${isAr ? 'تثبيت العصا اليسرى (Hold LS)' : 'Hold Left Stick (LS)'}</option>
          </select>
        </label>
        <label class="vc-stack" style="gap:4px;font-size:12.5px;">
          <span style="color:var(--vc-fg-subtle);">${isAr ? 'توسيط كاميرا السيارة تلقائياً' : 'Vehicle Camera Auto-Center'}</span>
          <select id="ctlAutoCenter">
            <option value="auto"${draft.vehicleAutoCenter === 'auto' ? ' selected' : ''}>${isAr ? 'تلقائي (1.5 ثانية)' : 'Auto (1.5s)'}</option>
            <option value="off"${draft.vehicleAutoCenter === 'off' ? ' selected' : ''}>${isAr ? 'إيقاف (تحكم حر بالماوس)' : 'Off (Free Mouse Look)'}</option>
            <option value="on"${draft.vehicleAutoCenter === 'on' ? ' selected' : ''}>${isAr ? 'أصلي (مثل الكونسول)' : 'Stock (Console)'}</option>
          </select>
        </label>
      </div>

      <div class="vc-row" style="margin-bottom:14px;">
        <label class="vc-toggle"><input type="checkbox" id="ctlInvertY"${draft.invertY ? ' checked' : ''} /><span>${isAr ? 'عكس محور Y' : 'Invert Y'}</span></label>
        <label class="vc-toggle"><input type="checkbox" id="ctlNativeAim"${draft.nativeAim ? ' checked' : ''} /><span>${isAr ? 'تصويب فأرة مباشر' : 'Native Mouse Aim'}</span></label>
        <label class="vc-toggle"><input type="checkbox" id="ctlKbDrive"${draft.keyboardDriving ? ' checked' : ''} /><span>${isAr ? 'قيادة بالكيبورد' : 'Keyboard Driving'}</span></label>
        <label class="vc-toggle"><input type="checkbox" id="ctlMenuMouse"${draft.menuMouse ? ' checked' : ''} /><span>${isAr ? 'استخدام الماوس في القوائم' : 'Mouse in Menus'}</span></label>
        <label class="vc-toggle"><input type="checkbox" id="ctlWheelWep"${draft.wheelWeaponSwitch ? ' checked' : ''} /><span>${isAr ? 'تبديل الأسلحة بالعجلة' : 'Scroll Wheel Weapons'}</span></label>
        <label class="vc-toggle"><input type="checkbox" id="ctlAutoPad"${draft.autoPadLayout ? ' checked' : ''} /><span>${isAr ? 'تخطيط تحكم تلقائي' : 'Auto Controller Layout'}</span></label>
      </div>

      <div class="vc-row-between" style="margin-bottom:12px;">
        <input type="search" id="ctlSearch" placeholder="${isAr ? 'ابحث عن حركة أو زر…' : 'Search action or key…'}" value="${esc(search)}" style="flex:1;min-width:200px;max-width:340px;" />
        <div class="vc-row" style="gap:8px;">
          <span class="vc-badge vc-badge-warn" id="ctlDirtyBadge"${dirty ? '' : ' hidden'}>${isAr ? 'تغييرات غير محفوظة' : 'Unsaved Changes'}</span>
          <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="ctlSaveBtn" ${busy ? 'disabled' : ''}>${isAr ? 'حفظ الاختصارات' : 'Save Controls'}</button>
          <button type="button" class="vc-btn ${resetConfirm ? 'vc-btn-danger' : 'vc-btn-ghost'} vc-btn-sm" id="ctlResetBtn" ${busy ? 'disabled' : ''}>
            ${resetConfirm ? (isAr ? 'اضغط مجدداً للتأكيد!' : 'Click again to confirm reset') : (isAr ? 'إعادة الافتراضي' : 'Reset to Defaults')}
          </button>
        </div>
      </div>

      <div class="vc-stack" id="ctlGroupsScroll" style="gap:9px;max-height:420px;overflow-y:auto;padding-inline-end:4px;">
        ${groupsHtml || `<p class="vc-card-sub">${isAr ? 'لا توجد نتائج مطابقة.' : 'No matching controls found.'}</p>`}
      </div>
    `
  }

  const render = () => {
    if (disposed) return
    const prevGroupsScroll = container.querySelector<HTMLElement>('#ctlGroupsScroll')?.scrollTop ?? 0
    const prevWorkspaceScroll = document.querySelector<HTMLElement>('.workspace-scroll')?.scrollTop ?? 0
    const openDetailsKeys = new Set<string>()
    container.querySelectorAll<HTMLDetailsElement>('details[open]').forEach((det) => {
      const sum = det.querySelector('summary')?.textContent?.trim()
      if (sum) openDetailsKeys.add(sum)
    })
    const isAr = getLang() === 'ar'
    const mode = currentMode()
    const launch = ctx.config.launch

    container.innerHTML = `
      <div class="vc-stack" dir="${isAr ? 'rtl' : 'ltr'}">
        <section class="vc-card">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'طريقة التحكم ورموز الأزرار' : 'Input Device & Button Prompts'}</h2>
              <p class="vc-card-sub">${isAr ? 'اختر جهاز اللعب ليظهر داخل اللعبة بالرموز الصحيحة تلقائياً.' : 'Choose how you play — button prompts adapt automatically inside the game.'}</p>
            </div>
            <span class="vc-badge vc-badge-ok">${isAr ? 'أزرارك محفوظة دائماً' : 'Keys Always Preserved'}</span>
          </div>

          <div class="vc-grid-3">
            <button type="button" class="vc-choice-card${mode === 'mnk' ? ' is-active' : ''}" data-ctl-mode="mnk">
              ${ICON_KB}
              <strong style="font-size:14px;">${isAr ? 'لوحة المفاتيح والفأرة' : 'Keyboard & Mouse'}</strong>
              <span style="font-size:12px;color:var(--vc-fg-subtle);">${isAr ? 'رموز المفاتيح وتصويب فأرة سلس.' : 'PC key prompts with responsive mouse aim.'}</span>
            </button>
            <button type="button" class="vc-choice-card${mode === 'playstation' ? ' is-active' : ''}" data-ctl-mode="playstation">
              ${ICON_PS}
              <strong style="font-size:14px;">${isAr ? `يد ${bdi('PlayStation')}` : 'PlayStation Controller'}</strong>
              <span style="font-size:12px;color:var(--vc-fg-subtle);">${isAr ? `رموز ${bdi('PS5/PS4')} ودعم ${bdi('DualSense')}.` : 'PS5/PS4 symbols with DualSense support.'}</span>
            </button>
            <button type="button" class="vc-choice-card${mode === 'xbox' ? ' is-active' : ''}" data-ctl-mode="xbox">
              ${ICON_XBOX}
              <strong style="font-size:14px;">${isAr ? `يد ${bdi('Xbox')}` : 'Xbox Controller'}</strong>
              <span style="font-size:12px;color:var(--vc-fg-subtle);">${isAr ? `رموز ${bdi('Xbox')} الأصلية وتشغيل فوري.` : 'Native Xbox button prompts out of the box.'}</span>
            </button>
          </div>

          <div class="vc-status-slot" style="min-height:44px;margin-top:10px;display:flex;align-items:center;">
            ${errorMsg ? `<div class="vc-banner is-danger" dir="auto" style="width:100%;margin:0;">${esc(errorMsg)}</div>` : statusMsg ? `<div class="vc-banner is-ok" style="width:100%;margin:0;">${esc(statusMsg)}</div>` : ''}
          </div>

          ${
            mode === 'xbox'
              ? `<div class="vc-banner is-ok" style="margin-top:12px;">${
                  isAr
                    ? 'يد Xbox جاهزة للعمل فوراً (Plug & Play) — فقط وصلها واضغط تشغيل!'
                    : 'Xbox Controller is Plug & Play ready — just connect your controller and press Play!'
                }</div>`
              : ''
          }

          ${
            mode === 'playstation'
              ? `<div class="vc-card" style="margin-top:14px;background:rgba(255,255,255,0.03);">
                  <div class="vc-card-head" style="margin-bottom:8px;">
                    <h3 class="vc-card-title" style="font-size:14.5px;">${isAr ? `ميزات يد ${bdi('DualSense')}` : 'DualSense Features'}</h3>
                  </div>
                  <div class="vc-row">
                    <label class="vc-toggle"><input type="checkbox" id="dsTriggers"${dsState.dsTriggers ? ' checked' : ''} /><span>${isAr ? 'الزناد التفاعلي' : 'Adaptive Triggers'}</span></label>
                    <label class="vc-toggle"><input type="checkbox" id="dsHaptics"${dsState.dsHaptics ? ' checked' : ''} /><span>${isAr ? 'الاهتزاز اللمسي' : 'Haptic Feedback'}</span></label>
                    <label class="vc-toggle"><input type="checkbox" id="dsSpeaker"${dsState.dualsenseSpeaker ? ' checked' : ''} /><span>${isAr ? 'مكبر صوت اليد' : 'Controller Speaker'}</span></label>
                    <label class="vc-toggle"><input type="checkbox" id="dsLightbar"${dsState.dsLightbar ? ' checked' : ''} /><span>${isAr ? 'إضاءة اليد' : 'Lightbar'}</span></label>
                  </div>
                  <div class="vc-grid-2" style="margin-top:12px;">
                    <label class="vc-stack" style="gap:4px;font-size:12px;">
                      <span style="color:var(--vc-fg-subtle);">${isAr ? 'تعريف اليد' : 'PS Input Driver'}</span>
                      <select id="dsInput">
                        <option value="auto"${launch.dsInput === 'auto' ? ' selected' : ''}>${isAr ? 'تلقائي' : 'Auto'}</option>
                        <option value="native"${launch.dsInput === 'native' ? ' selected' : ''}>Native</option>
                        <option value="sdl"${launch.dsInput === 'sdl' ? ' selected' : ''}>SDL</option>
                      </select>
                    </label>
                    <label class="vc-stack" style="gap:4px;font-size:12px;">
                      <span style="color:var(--vc-fg-subtle);">${isAr ? 'قوة الزناد' : 'Trigger Strength'}: <strong id="dsStrengthVal">${dsState.dsTriggerStrength}</strong></span>
                      <input type="range" id="dsStrength" min="0" max="100" step="1" value="${dsState.dsTriggerStrength}" />
                    </label>
                  </div>
                  <div style="margin-top:12px;">
                    <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="dsSaveBtn">${isAr ? 'حفظ إعدادات DualSense' : 'Save DualSense Settings'}</button>
                  </div>
                </div>`
              : ''
          }
        </section>

        ${
          mode === 'mnk'
            ? `<section class="vc-card">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'تخصيص الكيبورد والماوس' : 'Keyboard & Mouse Bindings'}</h2>
              <p class="vc-card-sub">${
                isAr
                  ? `اضغط على أي زر لإعادة تعيينه فوراً. ملف ${bdi('bindings.ini')} محفوظ دائماً عند التحديث.`
                  : `Click any keycap to rebind live. Your ${bdi('bindings.ini')} is never overwritten on updates.`
              }</p>
            </div>
            <div class="vc-row" style="gap:8px;">
              <span class="vc-badge ${payload?.exists ? 'vc-badge-ok' : 'vc-badge-muted'}">${payload?.exists ? bdi('bindings.ini') : (isAr ? 'افتراضي' : 'Default')}</span>
            </div>
          </div>

          ${listening ? `<div class="vc-banner is-info" style="margin-bottom:10px;display:flex;align-items:center;justify-content:space-between;gap:10px;">
            <span>${isAr ? 'اضغط أي مفتاح أو زر ماوس الآن للتعيين… (Esc للإلغاء)' : 'Press any key or mouse button now… (Esc cancels)'}</span>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-cap-cancel="1" id="ctlCancelListen">${isAr ? 'إلغاء' : 'Cancel'}</button>
          </div>` : ''}

          ${showKbEditor ? renderKbEditorSection(isAr) : ''}
        </section>`
            : ''
        }
      </div>
    `

    container.querySelectorAll<HTMLButtonElement>('[data-ctl-mode]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const raw = btn.dataset.ctlMode
        const nextMode: InputMode = raw === 'playstation' || raw === 'xbox' ? raw : 'mnk'
        if (nextMode !== 'mnk') stopListening()
        showKbEditor = nextMode === 'mnk'
        statusMsg = ''
        errorMsg = ''
        const prev = ctx.config
        const next: Config = { ...ctx.config, launch: { ...ctx.config.launch, inputMode: nextMode } }
        ctx.setConfig(next)
        render()
        try {
          await ctx.saveConfig()
          const ar = getLang() === 'ar'
          statusMsg =
            nextMode === 'playstation'
              ? ar
                ? 'تم حفظ يد PlayStation.'
                : 'PlayStation Controller saved.'
              : nextMode === 'xbox'
                ? ar
                  ? 'تم حفظ يد Xbox.'
                  : 'Xbox Controller saved.'
                : ar
                  ? 'تم حفظ الكيبورد والماوس.'
                  : 'Keyboard & Mouse saved.'
        } catch (err) {
          ctx.setConfig(prev)
          errorMsg = String(err)
        }
        if (!disposed) render()
      })
    })

    container.querySelector('#ctlCancelListen')?.addEventListener('click', () => {
      stopListening()
      render()
    })

    container.querySelector<HTMLInputElement>('#dsTriggers')?.addEventListener('change', (e) => {
      const checked = (e.currentTarget as HTMLInputElement).checked
      dsState.dsTriggers = checked
      void persistDualSensePatches(
        [{ section: 'controls', key: 'ds_triggers', value: checked ? 'on' : 'off' }],
        { dsTriggers: checked },
      )
    })

    container.querySelector<HTMLInputElement>('#dsHaptics')?.addEventListener('change', (e) => {
      const checked = (e.currentTarget as HTMLInputElement).checked
      dsState.dsHaptics = checked
      void persistDualSensePatches(
        [{ section: 'controls', key: 'ds_haptics', value: checked ? 'on' : 'off' }],
        { dsHaptics: checked },
      )
    })

    container.querySelector<HTMLInputElement>('#dsSpeaker')?.addEventListener('change', (e) => {
      const checked = (e.currentTarget as HTMLInputElement).checked
      dsState.dualsenseSpeaker = checked
      void persistDualSensePatches(
        [{ section: 'controls', key: 'ds_speaker', value: checked ? 'on' : 'off' }],
        { dualsenseSpeaker: checked },
      )
    })

    container.querySelector<HTMLInputElement>('#dsLightbar')?.addEventListener('change', (e) => {
      const checked = (e.currentTarget as HTMLInputElement).checked
      dsState.dsLightbar = checked
      void persistDualSensePatches(
        [{ section: 'controls', key: 'ds_lightbar', value: checked ? 'on' : 'off' }],
        { dsLightbar: checked ? 'dynamic' : 'off' },
      )
    })

    container.querySelector<HTMLInputElement>('#dsStrength')?.addEventListener('input', (e) => {
      const v = Math.max(0, Math.min(100, Math.round(Number((e.currentTarget as HTMLInputElement).value))))
      dsState.dsTriggerStrength = Number.isFinite(v) ? v : dsState.dsTriggerStrength
      const label = container.querySelector<HTMLElement>('#dsStrengthVal')
      if (label) label.textContent = String(dsState.dsTriggerStrength)
    })

    container.querySelector<HTMLInputElement>('#dsStrength')?.addEventListener('change', (e) => {
      const v = Math.max(0, Math.min(100, Math.round(Number((e.currentTarget as HTMLInputElement).value))))
      dsState.dsTriggerStrength = Number.isFinite(v) ? v : dsState.dsTriggerStrength
      void persistDualSensePatches(
        [{ section: 'controls', key: 'ds_trigger_strength', value: String(dsState.dsTriggerStrength) }],
        { dsTriggerStrength: intToStrengthStr(dsState.dsTriggerStrength) },
      )
    })

    container.querySelector('#dsSaveBtn')?.addEventListener('click', async () => {
      const dsInput = (container.querySelector<HTMLSelectElement>('#dsInput')?.value ?? ctx.config.launch.dsInput) as Config['launch']['dsInput']
      const dsTriggers = container.querySelector<HTMLInputElement>('#dsTriggers')?.checked ?? dsState.dsTriggers
      const dsHaptics = container.querySelector<HTMLInputElement>('#dsHaptics')?.checked ?? dsState.dsHaptics
      const dualsenseSpeaker = container.querySelector<HTMLInputElement>('#dsSpeaker')?.checked ?? dsState.dualsenseSpeaker
      const dsLightbar = container.querySelector<HTMLInputElement>('#dsLightbar')?.checked ?? dsState.dsLightbar
      const rawStrength = Number(container.querySelector<HTMLInputElement>('#dsStrength')?.value ?? dsState.dsTriggerStrength)
      const dsTriggerStrength = Number.isFinite(rawStrength) ? Math.max(0, Math.min(100, Math.round(rawStrength))) : dsState.dsTriggerStrength
      dsState.dsTriggers = dsTriggers
      dsState.dsHaptics = dsHaptics
      dsState.dualsenseSpeaker = dualsenseSpeaker
      dsState.dsLightbar = dsLightbar
      dsState.dsTriggerStrength = dsTriggerStrength

      await persistDualSensePatches(
        [
          { section: 'controls', key: 'ds_triggers', value: dsTriggers ? 'on' : 'off' },
          { section: 'controls', key: 'ds_haptics', value: dsHaptics ? 'on' : 'off' },
          { section: 'controls', key: 'ds_speaker', value: dualsenseSpeaker ? 'on' : 'off' },
          { section: 'controls', key: 'ds_trigger_strength', value: String(dsTriggerStrength) },
          { section: 'controls', key: 'ds_lightbar', value: dsLightbar ? 'on' : 'off' },
        ],
        {
          dsInput,
          dsTriggers,
          dsHaptics,
          dualsenseSpeaker,
          dsTriggerStrength: intToStrengthStr(dsTriggerStrength),
          dsLightbar: dsLightbar ? 'dynamic' : 'off',
        },
      )
    })

    const markDirty = () => {
      dirty = true
      resetConfirm = false
      const badge = container.querySelector<HTMLElement>('#ctlDirtyBadge')
      if (badge) badge.hidden = false
      const resetBtn = container.querySelector<HTMLButtonElement>('#ctlResetBtn')
      if (resetBtn) {
        resetBtn.classList.remove('vc-btn-danger')
        resetBtn.classList.add('vc-btn-ghost')
        resetBtn.textContent = getLang() === 'ar' ? 'إعادة الافتراضي' : 'Reset to Defaults'
      }
    }

    container.querySelector<HTMLInputElement>('#ctlSens')?.addEventListener('input', (e) => {
      if (!draft) return
      const v = Number((e.currentTarget as HTMLInputElement).value)
      if (Number.isFinite(v) && v > 0) draft.sensitivity = v
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlAimSens')?.addEventListener('input', (e) => {
      if (!draft) return
      const v = Number((e.currentTarget as HTMLInputElement).value)
      if (Number.isFinite(v) && v > 0) draft.aimSensitivity = v
      markDirty()
    })
    container.querySelector<HTMLSelectElement>('#ctlSprint')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.sprintMode = (e.currentTarget as HTMLSelectElement).value as SprintMode
      markDirty()
    })
    container.querySelector<HTMLSelectElement>('#ctlAutoCenter')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.vehicleAutoCenter = (e.currentTarget as HTMLSelectElement).value as AutoCenterMode
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlInvertY')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.invertY = (e.currentTarget as HTMLInputElement).checked
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlNativeAim')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.nativeAim = (e.currentTarget as HTMLInputElement).checked
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlKbDrive')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.keyboardDriving = (e.currentTarget as HTMLInputElement).checked
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlMenuMouse')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.menuMouse = (e.currentTarget as HTMLInputElement).checked
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlWheelWep')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.wheelWeaponSwitch = (e.currentTarget as HTMLInputElement).checked
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlAutoPad')?.addEventListener('change', (e) => {
      if (!draft) return
      draft.autoPadLayout = (e.currentTarget as HTMLInputElement).checked
      markDirty()
    })
    container.querySelector<HTMLInputElement>('#ctlSearch')?.addEventListener('input', (e) => {
      const input = e.currentTarget as HTMLInputElement
      search = input.value
      const pos = input.selectionStart
      render()
      const next = container.querySelector<HTMLInputElement>('#ctlSearch')
      if (next) {
        next.focus()
        if (pos !== null) next.setSelectionRange(pos, pos)
      }
    })

    container.querySelectorAll<HTMLButtonElement>('[data-rebind-action]').forEach((btn) => {
      btn.addEventListener('click', (ev) => {
        ev.stopPropagation()
        const action = btn.dataset.rebindAction
        const slot = Number.parseInt(btn.dataset.rebindSlot ?? '-1', 10)
        if (action) startListening(action, slot)
      })
    })
    container.querySelectorAll<HTMLButtonElement>('[data-unbind-action]').forEach((btn) => {
      btn.addEventListener('click', (ev) => {
        ev.stopPropagation()
        if (!draft) return
        const action = btn.dataset.unbindAction
        const slot = Number.parseInt(btn.dataset.unbindSlot ?? '-1', 10)
        if (!action || slot < 0) return
        const nextKeys = [...(draft.keys[action] ?? [])]
        nextKeys.splice(slot, 1)
        draft.keys[action] = nextKeys
        markDirty()
        render()
      })
    })

    container.querySelector('#ctlSaveBtn')?.addEventListener('click', async () => {
      if (!draft) return
      busy = true
      statusMsg = ''
      errorMsg = ''
      resetConfirm = false
      render()
      try {
        payload = await invoke<BindingsPayload>('save_bindings', {
          bindingsPath: ctx.config.paths.bindings,
          gameDir: ctx.config.paths.gameDir,
          bindings: draft,
        })
        draft = structuredClone(payload.bindings)
        dirty = false
        statusMsg = getLang() === 'ar' ? 'تم حفظ ملف الاختصارات بنجاح.' : 'Bindings saved cleanly.'
      } catch (err) {
        errorMsg = String(err)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#ctlResetBtn')?.addEventListener('click', async () => {
      if (!resetConfirm) {
        resetConfirm = true
        render()
        return
      }
      resetConfirm = false
      busy = true
      statusMsg = ''
      errorMsg = ''
      render()
      try {
        payload = await invoke<BindingsPayload>('reset_bindings', {
          bindingsPath: ctx.config.paths.bindings,
          gameDir: ctx.config.paths.gameDir,
        })
        draft = structuredClone(payload.bindings)
        dirty = false
        statusMsg = getLang() === 'ar' ? 'تمت استعادة الاختصارات الافتراضية.' : 'Default bindings restored.'
      } catch (err) {
        errorMsg = String(err)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    if (openDetailsKeys.size > 0) {
      container.querySelectorAll<HTMLDetailsElement>('details').forEach((det) => {
        const sum = det.querySelector('summary')?.textContent?.trim()
        if (sum && openDetailsKeys.has(sum)) det.open = true
      })
    }
    const nextGroups = container.querySelector<HTMLElement>('#ctlGroupsScroll')
    if (nextGroups && prevGroupsScroll > 0) nextGroups.scrollTop = prevGroupsScroll
    const nextWs = document.querySelector<HTMLElement>('.workspace-scroll')
    if (nextWs && prevWorkspaceScroll > 0) nextWs.scrollTop = prevWorkspaceScroll
  }

  render()
  void (async () => {
    busy = true
    try {
      const [bindingsResult, lmbResult] = await Promise.allSettled([
        invoke<BindingsPayload>('load_bindings', {
          bindingsPath: ctx.config.paths.bindings,
          gameDir: ctx.config.paths.gameDir,
        }),
        invoke<LmbStateDto>('lmb_get_state'),
      ])
      if (bindingsResult.status === 'fulfilled') {
        payload = bindingsResult.value
        draft = structuredClone(payload.bindings)
      } else {
        payload = null
        draft = null
        errorMsg = getLang() === 'ar'
          ? `تعذّر تحميل ملف الأزرار: ${String(bindingsResult.reason)}`
          : `Could not load bindings: ${String(bindingsResult.reason)}`
      }
      if (lmbResult.status === 'fulfilled' && lmbResult.value?.values) {
        const vals = lmbResult.value.values
        if (vals['controls.ds_triggers'] !== undefined) {
          dsState.dsTriggers = vals['controls.ds_triggers'] === 'on'
        }
        if (vals['controls.ds_haptics'] !== undefined) {
          dsState.dsHaptics = vals['controls.ds_haptics'] === 'on'
        }
        if (vals['controls.ds_speaker'] !== undefined) {
          dsState.dualsenseSpeaker = vals['controls.ds_speaker'] === 'on'
        }
        if (vals['controls.ds_trigger_strength'] !== undefined) {
          dsState.dsTriggerStrength = strengthStrToInt(vals['controls.ds_trigger_strength'])
        }
        if (vals['controls.ds_lightbar'] !== undefined) {
          dsState.dsLightbar = vals['controls.ds_lightbar'] === 'on'
        }
      }
    } finally {
      busy = false
      if (!disposed) render()
    }
  })()

  return () => {
    disposed = true
    stopListening()
  }
}
