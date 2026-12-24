export type Values = Record<string, string>
export type Tab = 'Play' | 'Setup' | 'Settings' | 'Runtimes' | 'Mods' | 'Console'
export type ProcessKind = 'play' | 'shaders' | 'profile'
export type SettingsTab = 'graphics' | 'upscaling' | 'keybinds' | 'game' | 'advanced'
export type AppMode = 'quick-play' | 'wizard' | 'full'
export type InputMode = 'auto' | 'mnk' | 'playstation' | 'xbox'
export type LmbPresetId =
  | 'ultra_low_6gb'
  | 'low_spec_8gb'
  | 'series_s'
  | 'series_x'
  | 'ps5_pro'
  | 'high_end_pc'
  | 'exp_crisp_rt'
  | 'exp_ray_recon'
  | 'custom'
export type HardwareTierId =
  | LmbPresetId
  | '6gb-weak-cpu'
  | '8-12gb-weak-cpu'
  | '8-12gb-power-cpu'
  | '12gb-plus'
  | 'ps5-pro'
  | 'cinematics'
  | 'highest-quality'
export type TunePresetId =
  | 'dukkan-enhanced'
  | '6gb-vram'
  | 'series-s'
  | 'series-x'
  | 'ps5-pro'
  | 'cinematic'
  | HardwareTierId
export type ShellViewId = 'play' | 'graphics' | 'controls' | 'mods' | 'system'
export type TuneMode = TunePresetId | 'custom' | 'profile'
export type ThemePreset = 'dukkan' | 'vice-dusk' | 'leonida-keys' | 'jason-lucia'
export type GpuTier = 'rtx50' | 'rtx40' | 'rtx2030' | 'fallback'
export type CpuTier = 'low' | 'mid' | 'high'
export type SprintMode = 'click' | 'hold' | 'tap' | 'holda'
export type PromptStyle = 'auto' | 'keys' | 'xbox' | 'playstation'
export type AutoCenterMode = 'auto' | 'off' | 'on'
export type LogFilter = 'all' | 'game' | 'shaders'
export type ArabicMode = 'off' | 'subtitles' | 'full'
export type ArabicFont = 'ibm_plex' | 'thmanyah_sans' | 'thmanyah_serif' | 'tahoma'

export interface ArabicModStatus {
  installed: boolean
  activeMode: ArabicMode
  activeFont: ArabicFont
  missingCount: number
  modsDir?: string | null
  repaired?: boolean
}

export interface ArabicProgress {
  stage: string
  message: string
  bytes: number
  total: number | null
}

export interface Paths {
  gameDir: string
  larpExe: string
  dataDir: string
  cacheDir: string
  bindings: string
  shaderReplace: string
  modsDir: string
}

export interface LaunchOptions {
  console: string
  resolution: string
  skipIntro: boolean
  streamBudget: number | null
  cardBudget: number | null
  ultimateEdition: boolean
  viceCityPack: boolean
  dlssPreset: string
  dlssInt8: string
  rt: string
  mipBias: number | null
  subrenderWorkers: number
  lazyPipelines: boolean
  perfOverlay: 'off' | 'mini' | 'detail'
  panelCorner: 'top-left' | 'top-right' | 'bottom-left' | 'bottom-right'
  ultrawide: boolean
  allowTearing: boolean
  vsync: boolean
  asyncCompute: boolean
  weatherFix: boolean
  dsTriggers: boolean
  dsTriggerStrength: string
  dsLightbar: string
  dsHaptics: boolean
  dstorageCacheGb: number | null
  useMfgUnlocker: boolean
  mfgUnlocker: string
  keptMipsMb: number | null
  prepareMode: 'full' | 'balanced' | 'fast'
  hidePipelineBanner: boolean
  autoMinimize: boolean
  gameLanguage: string
  rainFix: boolean
  gpuCrashDiagnostics: boolean
  dsInput: 'auto' | 'native' | 'sdl'
  shaderReplaceMode: 'auto' | 'native' | 'pack'
  cpuCoresPolicy: 'fast' | 'tiers' | 'title' | 'spread' | 'free'
  nvapiCvv: boolean
  memoryMode: 'auto' | 'low_ram'
  frameGenerator: 'auto' | 'dlss' | 'fsr' | 'mvfg' | 'ditto' | 'xess' | 'skodar'
  dualsenseSpeaker: boolean
  overlayLegacy: boolean
  inputMode?: InputMode
}

export interface Theme {
  preset: string
  colors: Values
}

export interface Config {
  paths: Paths
  launch: LaunchOptions
  theme: Theme
  simpleMode: boolean
  autoTuneMode: TuneMode
  autoTunedSignature: string
  arabicMode: ArabicMode
  arabicFont: ArabicFont
  updateChannel?: 'stable' | 'experimental' | string
  activeProfile?: string | null
  onboardingCompleted?: boolean
  hardwareTier?: string
}

export interface ProfileLauncherSettings {
  console: string
  resolution: string
  upscaler?: string | null
  dlssPreset: string
  dlssInt8: string
  rt: string
  frameGenerator: string
  useMfgUnlocker: boolean
  simpleMode: boolean
  autoTuneMode: string
  arabicMode: string
  arabicFont: string
  theme?: Theme | null
  [key: string]: unknown
}

export interface ProfileAppPrefs {
  language?: string | null
  audioMuted?: boolean | null
}

export interface UserProfile {
  schemaVersion: number
  id: string
  name: string
  createdAt: string
  updatedAt: string
  trackHint: string
  includeKeybinds: boolean
  isBuiltIn?: boolean
  readOnly?: boolean
  activeProfile?: string | null
  launcher: ProfileLauncherSettings
  settingsIni?: string | null
  menuStyleIni?: string | null
  bindingsIni?: string | null
  appPrefs?: ProfileAppPrefs | null
  [key: string]: unknown
}

export interface ProfileListResult {
  profiles: UserProfile[]
  activeProfile: string | null
  hasUndoSnapshot: boolean
}

export interface ProfileApplyResult {
  profile: UserProfile
  appliedKeybinds: boolean
  warnings: string[]
}

export interface HardwareProfile {
  tier: GpuTier
  cpuTier: CpuTier
  isRtx: boolean
  supportsMfgSelector: boolean
  console: string
  resolution: string
  ultrawide: boolean | null
  texture: string
  upscaler: string
  upscalerMode: string
  dlssPreset: string
  dlssInt8: string
  frameGeneration: string
  frameGenerator: string
  useMfgUnlocker: boolean
  reflex: string
  drawScale: string
  crowdDensity: string
  trafficDensity: string
  smallCullThreshold: string
  frameRate: string
  motionBlur: string
  subrenderWorkers: number
  asyncCompute: boolean
  allowTearing: boolean
  vsync: boolean
  rainFix: boolean
  upscalerSharpening: string
  hdr: string
  gameSettings?: Values
  tierId?: HardwareTierId | string
  recommendedTierId?: HardwareTierId | string
}


export interface Definition {
  key: string
  label: string
  description: string
  choices: string[]
  defaultDetail: string | null
  advanced: boolean
  launchOnly: boolean
}

export interface Bootstrap {
  appVersion: string
  updatesEnabled: boolean
  language?: 'en' | 'ar'
  audioMuted?: boolean
  config: Config
  configPath: string
  defaultLaunch: LaunchOptions
  definitions: Definition[]
  notice: string | null
  savesRecovered?: number
}

export interface GameUpdateStatus {
  updateAvailable: boolean
  installedVersion: string | null
  latestVersion: string
  setupExeFound: boolean
}

export interface DriveSpaceRequirement {
  drive: string
  requiredBytes: number
  freeBytes: number
  shortageBytes: number
  ok: boolean
}

export interface SpacePreflight {
  ok: boolean
  drives: DriveSpaceRequirement[]
}

export interface UpdateInfo {
  currentVersion: string
  latestVersion: string
  updateAvailable: boolean
  releaseName: string
  releaseUrl: string
  notes: string
  assetUrl: string | null
  assetSize: number | null
  checksumsUrl: string | null
  checksumsSigUrl: string | null
  source?: string
  spaceCheck?: SpacePreflight | null
}

export interface UpdateProgress {
  stage: string
  message: string
  bytes: number
  total: number | null
}

export interface PreviousPortRollbackStatus {
  available: boolean
  portDir: string | null
  portExe: string | null
  sourceVersion: string | null
  hasPreV3Backup: boolean
  hasClassicBackup: boolean
  hasLegacyCache: boolean
  legacyCacheName: string | null
  enginePresent: boolean
  engineIntact: boolean
  activeDataDir: string
  reason: string | null
  reasonCode?: 'not_found' | 'engine_missing' | 'engine_v3_mixed' | string | null
}

export interface RollbackOptions {
  restoreShortcuts: boolean
  launchNow: boolean
}

export interface RollbackResult {
  ok: boolean
  portDir: string
  portExe: string
  sourceVersion: string | null
  savesBackupZip: string | null
  restoredFiles: string[]
  shortcutsRestored: string[]
  launched: boolean
  warnings: string[]
}

export interface ClassicSwitchOptions {
  restoreShortcuts: boolean
  launchNow: boolean
}

export interface ClassicSwitchResult {
  ok: boolean
  branch: 'previous_port' | 'compat_installed' | 'compat_downloaded'
  portDir: string
  portExe: string
  sourceVersion: string | null
  savesBackupZip: string | null
  restoredFiles: string[]
  shortcutsRestored: string[]
  launched: boolean
  warnings: string[]
}

export type GpuArch = 'turing' | 'ampere' | 'ada' | 'blackwell' | 'rdna2' | 'rdna3' | 'rdna4' | 'arc' | 'unknown'

export interface Hardware {
  gpu: string | null
  arch: GpuArch
  vendorId?: number | null
  vramBytes: number | null
  vramBudgetBytes?: number
  vramCurrentUsageBytes?: number
  logicalCores: number
  cpu?: string | null
  os: string
  driver?: string | null
  monitorMaxWidth?: number | null
  monitorMaxHeight?: number | null
}

export interface ProcessStatus {
  kind: ProcessKind
  active: boolean
  code?: string | null
  message: string
  done: number | null
  total: number | null
  failed: boolean
  shaderVerified?: boolean | null
}

export type ShaderPrepReason =
  | 'verified'
  | 'missing_paths'
  | 'never_prepared'
  | 'cache_empty'
  | 'gpu_changed'
  | 'driver_changed'
  | 'engine_updated'
  | 'shader_replace_changed'
  | 'game_changed'
  | 'cache_dir_changed'

export interface ShaderPrepStatus {
  verified: boolean
  reason: ShaderPrepReason
  cacheHasEntries: boolean
  completedAtUnix: number | null
  spaceOk?: boolean
  spaceDrive?: string | null
  spaceFreeBytes?: number | null
  spaceRequiredBytes?: number | null
  spaceShortageBytes?: number | null
}

export type PlayGateReason =
  | 'missing_paths'
  | 'activation_required'
  | 'activation_pc_mismatch'
  | 'runtimes_installing'
  | 'runtimes_missing'
  | 'arabic_installing'
  | 'playing'
  | 'profile_running'
  | 'shaders_compiling'
  | 'shaders_checking'
  | 'shaders_low_space'
  | 'shaders_canceled'
  | 'shaders_failed'
  | 'shaders_needed'
  | 'ready'

export interface LogLine {
  source: string
  text: string
}

export interface StoredLogLine extends LogLine {
  category: 'game' | 'shaders'
  timestamp: string
}

export interface Package {
  id: string
  title: string
  detail: string
  folder: string
  optional: boolean
  status: 'Verified' | 'Installed' | 'Missing'
  missing: string[]
  mismatched: string[]
}

export interface RuntimeProgress {
  id: string
  message: string
  bytes: number
  total: number | null
}

export interface PathCheckState {
  state: 'ok' | 'missing' | 'optional' | 'error'
  detail: string
}

export interface ShaderStats {
  translated: number | null
  total: number | null
  cached: number | null
  pipelines: number | null
  pipelinesTotal: number | null
}

export interface LiveTelemetry {
  startedAt: number | null
  fps: number | null
  frameMs: number | null
}

export interface Bindings {
  enabled?: boolean
  autoPadLayout?: boolean
  sensitivity: number
  nativeAim: boolean
  aimSensitivity: number
  invertY: boolean
  menuMouse: boolean
  prompts: PromptStyle
  keyboardDriving: boolean
  vehicleAutoCenter: AutoCenterMode
  nativeActions: boolean
  wheelWeaponSwitch: boolean
  sprintMode: SprintMode
  keys: Record<string, string[]>
}

export interface BindingsPayload {
  path: string
  exists: boolean
  bindings: Bindings
}

export interface SetupCheck {
  id: string
  title: string
  status: 'ok' | 'warn' | 'bad' | 'info'
  detail: string
  fix?: string | null
  admin: boolean
  reboot: boolean
  targetConsole?: string
  targetTexture?: string
}

export interface BatchFixFailure {
  id: string
  error: string
}

export interface BatchFixReport {
  applied: string[]
  messages: Record<string, string>
  failed: BatchFixFailure[]
  rebootNeeded: boolean
}

export interface SaveSource {
  dataDir: string
  label: string
  slots: number
  newest: number
}

export interface ActivationStatus {
  valid: boolean
  reason: string
  codePrefix: string | null
  activatedAt: string | null
  receiptPath: string
}

export interface PortActivationResult {
  ok: boolean
  status: string
  activatedAt: string | null
  retry: boolean
  codePrefix: string | null
  whatsappUrl: string | null
  messageEn: string
  messageAr: string
  activation: ActivationStatus
}

// Unified v3 setup, preflight, download, storage & migration contracts (camelCase serde)

export interface MirrorProbeResult {
  host: string
  probeUrl: string
  reachable: boolean
  statusCode: number | null
  latencyMs: number
  detail: string
}

export interface PreflightCheckItem {
  id: string
  level: 'green' | 'yellow' | 'red'
  titleEn: string
  titleAr: string
  detailEn: string
  detailAr: string
  actionUrl: string | null
  actionLabelEn: string | null
  actionLabelAr: string | null
  actionKind?: string | null
}

export interface PreflightReport {
  canProceed: boolean
  osSummary: string
  gpuSummary: string
  filesystem: string
  availableBytes: number
  requiredBytes: number
  remainingNeededBytes: number
  checks: PreflightCheckItem[]
  mirrors: MirrorProbeResult[]
}

export interface DownloadProgress {
  currentFile: string
  filesDone: number
  filesTotal: number
  bytesDone: number
  totalBytes: number
  activeHost: string
  stage: string
  speedBps: number
  etaSeconds: number | null
}

export interface StorageCategory {
  id: string
  labelEn: string
  labelAr: string
  path: string
  bytes: number
  fileCount: number
  removable: boolean
}

export interface StorageScanResult {
  rootPath: string
  totalBytes: number
  freeBytes: number
  categories: StorageCategory[]
  scannedAtUnix: number
}

export interface CleanupRequest {
  categoryIds: string[]
  dryRun?: boolean
}

export interface CleanupResult {
  ok: boolean
  freedBytes: number
  removedCount: number
  skippedPaths: string[]
  errors: string[]
}

export interface MigrationStatus {
  detected: boolean
  sourceVersion: string | null
  sourceDir: string | null
  targetDir: string
  migrated: boolean
  itemsMigrated: string[]
  warnings: string[]
}

export interface LaunchModeInfo {
  mode: AppMode
  fromSteam: boolean
  existingGameDetected: boolean
  onboardingCompleted: boolean
  gameDir: string | null
  portDir: string
  hasValidReceipt: boolean
}

export interface SteamStatus {
  installed: boolean
  running: boolean
  added: boolean
  steamPath: string | null
  userCount: number
}

export interface SteamShortcutResult {
  ok: boolean
  added: boolean
  running: boolean
  usersUpdated: number
  backupCreated: boolean
  restartRequired?: boolean
  message: string
}

export interface DriveInfo {
  letter: string
  rootPath: string
  label: string
  filesystem: string
  freeBytes: number
  totalBytes: number
  isNtfs: boolean
  isSsd: boolean
  driveKind: 'ssd' | 'hdd' | 'unknown' | string
  enoughSpace: boolean
  recommended: boolean
  hasExistingGame: boolean
  gtaRoot: string
  gameDir: string
  portDir: string
}

export interface VcppInstallResult {
  ok: boolean
  cancelled: boolean
  rebootRecommended: boolean
  messageEn: string
  messageAr: string
}

export interface DownloadOutcome {
  status: string
  degradationStep: number
  verifyResult: string
  filesVerified: number
  filesDeferred: number
  filesRepaired: number
  bytesTransferred: number
  totalBytes: number
  mirrorSwitches: number
  retryCount: number
  hostUsed: string
  quarantinedFiles: string[]
  deficitBytes: number | null
  messageEn: string
  messageAr: string
}

export interface VerifyRepairReport {
  ok: boolean
  cancelled: boolean
  updateRequired: boolean
  authFailed?: boolean
  verifiedOk: number
  repaired: number
  fetchedDeferred: number
  missingUnrepaired: number
  quarantinedFiles: string[]
  bytesTransferred: number
  mirrorSwitches: number
  retryCount: number
  hostUsed: string
  messageEn: string
  messageAr: string
}

export interface ExistingFolderResult {
  ok: boolean
  cancelled: boolean
  path: string
  verified: VerifyRepairReport | null
  messageEn: string
  messageAr: string
  warningEn?: string
  warningAr?: string
  driveKind?: string
}

export interface ManifestPreview {
  gameId: string
  dataVersion: string
  totalBytes: number
  minClientVersion: string
  updateRequired: boolean
  fileCount: number
  criticalCount: number
  optionalCount: number
  rootsHash: string
  mirrorHosts: string[]
}

export interface EngineEnsureResult {
  ready: boolean
  exePath: string | null
  cacheDir?: string | null
  source: string | null
  version?: string | null
}

export interface ProcessStateDto {
  active: boolean
  kind: string | null
}

export interface LmbPresetDto {
  id: string
  label: string
  console: string
  description: string
  recommended: boolean
  manualOptIn: boolean
  experimental?: boolean
  minVramGb: number
  recommendedVramGb: number
  tierId: string
}

export interface UpgraderPrefsSummary {
  saveFileCount: number
  hasBindingsIni: boolean
  bindingsPath: string | null
  rollback: {
    available?: boolean
    version?: string | null
    previousExePath?: string | null
  }
  gpuVramGib: number | null
  recommendedPresetId: string
  prefsWizardVersion: number
  currentPrefsWizardVersion: number
  needsPrefsSheet: boolean
}

export interface LegacyCompatStatus {
  installed: boolean
  installDir: string | null
  exePath: string | null
  tag: string
  repo: string
  approxCacheGb: string
}

export interface LegacyCompatResult {
  ok: boolean
  installDir: string
  exePath: string
  tag: string
  repo: string
  cacheDir: string
  savesBackupZip: string | null
  bindingsPreserved: boolean
}

export interface LegacyCompatProgress {
  stage: string
  bytes: number
  total: number | null
  percent: number | null
  message: string
}

export interface LmbChoiceDto {
  value: string
  label: string
}

export interface LmbSettingMetaDto {
  id: string
  section: string
  key: string
  label: string
  tab: string
  tier: string
  when: string
  surface: string
  presetScope: string
  kind: string
  defaultValue: string
  choices: LmbChoiceDto[]
  min: number | null
  max: number | null
  step: number | null
  unit: string | null
  floatValues: number[] | null
}

export interface LmbRawKeyMetaDto {
  key: string
  label: string
  offset: number
  kind: string
  when: string
  choices: LmbChoiceDto[]
}

export interface LmbFeatureTruthDto {
  requested: string
  effective: string
  status: string
  detail: string | null
}

export interface LmbPipelineEffectiveDto {
  upscaler: LmbFeatureTruthDto
  rayReconstruction: LmbFeatureTruthDto
  frameGen: LmbFeatureTruthDto
  mfgUnlocker: LmbFeatureTruthDto
  dlss5Nr: LmbFeatureTruthDto
  latency: LmbFeatureTruthDto
  frameWarp: LmbFeatureTruthDto
  hdr: LmbFeatureTruthDto
  fgBackend: string
  fgMultiplier: string
  beerRrRequested: boolean
  beerRrActive: boolean
}

export interface LmbValuePatch {
  section: string
  key: string
  value: string | null
}

export interface LmbLockStatusDto {
  locked: boolean
  reason: string | null
  pid: number | null
  imageHint: string | null
}

export interface LmbStateDto {
  path: string
  exists: boolean
  activePreset: string
  recommendedPreset: string
  effectiveConsole: string
  lowMemoryActive: boolean
  totalRamMib: number
  lock: LmbLockStatusDto
  presets: LmbPresetDto[]
  settings: LmbSettingMetaDto[]
  rawKeys: LmbRawKeyMetaDto[]
  values: Values
  pipeline: LmbPipelineEffectiveDto
}

export interface ShellViewContext {
  config: Config
  definitions: Definition[]
  setConfig: (next: Config) => void
  saveConfig: () => Promise<void>
  refreshLang: () => void
  switchView: (view: ShellViewId) => void
  switchAppMode: (mode: AppMode) => Promise<void>
  isRunning: () => boolean
  setRunning: (val: boolean) => void
  activeProcessKind: string | null
  onProcessChange: (listener: (running: boolean, kind: string | null) => void) => () => void
  syncProcessState: () => Promise<ProcessStateDto>
  launchGame: () => Promise<void>
  stopGame: () => Promise<void>
  launchModeInfo: LaunchModeInfo | null
}
