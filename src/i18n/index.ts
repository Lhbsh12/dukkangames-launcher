import shellEn from './parts/shell.en.json'
import shellAr from './parts/shell.ar.json'
import setupEn from './parts/setup.en.json'
import setupAr from './parts/setup.ar.json'
import modsEn from './parts/mods.en.json'
import modsAr from './parts/mods.ar.json'
import controlsEn from './parts/controls.en.json'
import controlsAr from './parts/controls.ar.json'
import { overhaulEn } from './overhaul-en'
import { overhaulAr } from './overhaul-ar'

export type Lang = 'en' | 'ar'
export type I18nVars = Record<string, string | number>

type Dict = Record<string, unknown>

const STORAGE_KEY = 'dukkan.lang'

const DICTS: Record<Lang, Dict> = {
  en: {
    ...shellEn,
    ...setupEn,
    ...modsEn,
    ...controlsEn,
    ...overhaulEn,
  },
  ar: {
    ...shellAr,
    ...setupAr,
    ...modsAr,
    ...controlsAr,
    ...overhaulAr,
  },
}

let currentLang: Lang = readInitialLang()

function readInitialLang(): Lang {
  try {
    const saved = globalThis.localStorage?.getItem(STORAGE_KEY)
    if (saved === 'ar' || saved === 'en') return saved
  } catch {
    // Ignore storage access errors in restricted webviews.
  }
  return 'en'
}

function lookup(dict: Dict, key: string): string | undefined {
  let node: unknown = dict
  for (const part of key.split('.')) {
    if (node && typeof node === 'object' && part in (node as Dict)) {
      node = (node as Dict)[part]
    } else {
      return undefined
    }
  }
  return typeof node === 'string' ? node : undefined
}

export function getLang(): Lang {
  return currentLang
}

export function applyDir(lang: Lang = currentLang): void {
  const doc = globalThis.document
  if (!doc) return
  doc.documentElement.lang = lang
  doc.documentElement.dir = lang === 'ar' ? 'rtl' : 'ltr'
}

export function setLang(lang: Lang): void {
  currentLang = lang === 'ar' ? 'ar' : 'en'
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, currentLang)
  } catch {
    // Ignore storage access errors in restricted webviews.
  }
  applyDir(currentLang)
}

const HTML_ESCAPES: Record<string, string> = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
}

export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (ch) => HTML_ESCAPES[ch] ?? ch)
}

function interpolate(template: string, vars?: I18nVars, escapeVars = false): string {
  if (!vars) return template
  return template.replace(/\{(\w+)\}/g, (match, name: string) => {
    const value = vars[name]
    if (value === undefined) return match
    const str = String(value)
    return escapeVars ? escapeHtml(str) : str
  })
}

export function tText(key: string, vars?: I18nVars): string {
  const template = lookup(DICTS[currentLang], key) ?? lookup(DICTS.en, key) ?? key
  return interpolate(template, vars, false)
}

export function t(key: string, vars?: I18nVars): string {
  return escapeHtml(tText(key, vars))
}

export function tHtml(key: string, vars?: I18nVars): string {
  const found = lookup(DICTS[currentLang], key) ?? lookup(DICTS.en, key)
  if (found === undefined) return escapeHtml(key)
  return interpolate(found, vars, true)
}
