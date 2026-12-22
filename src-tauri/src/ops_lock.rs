use std::sync::{Arc, Mutex, MutexGuard};

/// All mutually-coordinated launcher operations.
///
/// The discriminant values correspond directly to row/column indices in [`OP_COMPAT_MATRIX`].
/// In particular, `CacheCleaning` = 5 (R5) and `ShaderPrep` = 6 (C6), with `R5C6 = BLK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum OpKind {
    Play = 0,
    Download = 1,
    VerifyRepair = 2,
    EngineUpdate = 3,
    LauncherUpdate = 4,
    CacheCleaning = 5,
    ShaderPrep = 6,
    ModMutation = 7,
    ModCatalogInstall = 8,
    ArabicSwitch = 9,
    Migration = 10,
    BackupRestore = 11,
    Activation = 12,
    LargePages = 13,
}

impl OpKind {
    pub const COUNT: usize = 14;

    pub const ALL: [OpKind; Self::COUNT] = [
        OpKind::Play,
        OpKind::Download,
        OpKind::VerifyRepair,
        OpKind::EngineUpdate,
        OpKind::LauncherUpdate,
        OpKind::CacheCleaning,
        OpKind::ShaderPrep,
        OpKind::ModMutation,
        OpKind::ModCatalogInstall,
        OpKind::ArabicSwitch,
        OpKind::Migration,
        OpKind::BackupRestore,
        OpKind::Activation,
        OpKind::LargePages,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            OpKind::Play => "play",
            OpKind::Download => "download",
            OpKind::VerifyRepair => "verify_repair",
            OpKind::EngineUpdate => "engine_update",
            OpKind::LauncherUpdate => "launcher_update",
            OpKind::CacheCleaning => "cache_cleaning",
            OpKind::ShaderPrep => "shader_prep",
            OpKind::ModMutation => "mod_mutation",
            OpKind::ModCatalogInstall => "mod_catalog_install",
            OpKind::ArabicSwitch => "arabic_switch",
            OpKind::Migration => "migration",
            OpKind::BackupRestore => "backup_restore",
            OpKind::Activation => "activation",
            OpKind::LargePages => "large_pages",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpCompat {
    Allow,
    Block,
}

pub const ALLOW: OpCompat = OpCompat::Allow;
pub const BLK: OpCompat = OpCompat::Block;

/// Symmetric 14×14 operation compatibility matrix.
///
/// Row/column order matches [`OpKind::ALL`]:
/// `0:Play 1:Download 2:VerifyRepair 3:EngineUpdate 4:LauncherUpdate 5:CacheCleaning`
/// `6:ShaderPrep 7:ModMutation 8:ModCatalogInstall 9:ArabicSwitch 10:Migration`
/// `11:BackupRestore 12:Activation 13:LargePages`
///
/// Explicit invariant: `OP_COMPAT_MATRIX[5][6] == BLK` (`CacheCleaning` vs `ShaderPrep`).
#[rustfmt::skip]
pub const OP_COMPAT_MATRIX: [[OpCompat; OpKind::COUNT]; OpKind::COUNT] = [
    //                0:Ply  1:Dnl  2:Ver  3:Eng  4:Lch  5:Cch  6:Shd  7:Mod  8:Cat  9:Arb 10:Mig 11:Bkp 12:Act 13:LgP
    /* 0:Play      */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, BLK,   BLK,   BLK,   ALLOW, ALLOW],
    /* 1:Download  */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, ALLOW, ALLOW, ALLOW, BLK,   BLK,   ALLOW, ALLOW],
    /* 2:VerifyRep */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, BLK,   BLK,   BLK,   ALLOW, ALLOW],
    /* 3:EngineUpd */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, BLK,   BLK,   BLK,   ALLOW, ALLOW],
    /* 4:LauncherU */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, ALLOW],
    /* 5:CacheCln  */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, ALLOW, ALLOW, BLK,   BLK,   ALLOW, ALLOW],
    /* 6:ShaderPrp */ [BLK,   ALLOW, BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, ALLOW, ALLOW, BLK,   BLK,   ALLOW, ALLOW],
    /* 7:ModMutate */ [BLK,   ALLOW, BLK,   BLK,   BLK,   ALLOW, ALLOW, BLK,   BLK,   BLK,   BLK,   BLK,   ALLOW, ALLOW],
    /* 8:ModCatIns */ [ALLOW, ALLOW, ALLOW, ALLOW, BLK,   ALLOW, ALLOW, BLK,   BLK,   ALLOW, BLK,   BLK,   ALLOW, ALLOW],
    /* 9:ArabicSw  */ [BLK,   ALLOW, BLK,   BLK,   BLK,   ALLOW, ALLOW, BLK,   ALLOW, BLK,   BLK,   BLK,   ALLOW, ALLOW],
    /* 10:Migratn  */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK],
    /* 11:BackupR  */ [BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK,   BLK],
    /* 12:Activatn */ [ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, BLK,   BLK,   BLK,   ALLOW],
    /* 13:LargePg  */ [ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, ALLOW, BLK,   BLK,   ALLOW, BLK],
];

/// Returns whether `a` and `b` may execute concurrently.
#[inline]
pub const fn compat(a: OpKind, b: OpKind) -> OpCompat {
    OP_COMPAT_MATRIX[a.index()][b.index()]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpConflict {
    pub requested: OpKind,
    pub blocked_by: OpKind,
}

impl std::fmt::Display for OpConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "operation '{}' is blocked by active operation '{}'",
            self.requested.label(),
            self.blocked_by.label()
        )
    }
}

impl std::error::Error for OpConflict {}

struct LockState {
    next_token: u64,
    active: Vec<(u64, OpKind)>,
}

/// Process-wide operation coordinator enforcing [`OP_COMPAT_MATRIX`].
pub struct OpLock {
    state: Mutex<LockState>,
}

impl Default for OpLock {
    fn default() -> Self {
        Self::new()
    }
}

impl OpLock {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(LockState {
                next_token: 1,
                active: Vec::new(),
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LockState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn acquire_token(&self, op: OpKind) -> Result<u64, OpConflict> {
        let mut state = self.lock_state();
        for &(_, active_op) in &state.active {
            if compat(op, active_op) == OpCompat::Block {
                return Err(OpConflict {
                    requested: op,
                    blocked_by: active_op,
                });
            }
        }
        let token = state.next_token;
        state.next_token = state.next_token.wrapping_add(1);
        state.active.push((token, op));
        Ok(token)
    }

    pub fn try_acquire(&self, op: OpKind) -> Result<OpGuard<'_>, OpConflict> {
        let token = self.acquire_token(op)?;
        Ok(OpGuard { lock: self, token })
    }

    pub fn active_ops(&self) -> Vec<OpKind> {
        self.lock_state().active.iter().map(|&(_, op)| op).collect()
    }

    pub fn is_active(&self, op: OpKind) -> bool {
        self.lock_state().active.iter().any(|&(_, a)| a == op)
    }

    fn release(&self, token: u64) {
        let mut state = self.lock_state();
        if let Some(pos) = state.active.iter().position(|&(t, _)| t == token) {
            state.active.swap_remove(pos);
        }
    }
}

/// RAII guard that releases its operation slot on drop (including stack unwind).
#[must_use = "dropping OpGuard immediately releases the operation lock"]
pub struct OpGuard<'a> {
    lock: &'a OpLock,
    token: u64,
}

impl std::fmt::Debug for OpGuard<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpGuard").field("token", &self.token).finish()
    }
}

impl Drop for OpGuard<'_> {
    fn drop(&mut self) {
        self.lock.release(self.token);
    }
}

/// Owned RAII guard that releases its operation slot on drop (including stack unwind).
#[must_use = "dropping OwnedOpGuard immediately releases the operation lock"]
pub struct OwnedOpGuard {
    lock: Arc<OpLock>,
    token: u64,
    kind: OpKind,
}

impl std::fmt::Debug for OwnedOpGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedOpGuard")
            .field("token", &self.token)
            .field("kind", &self.kind)
            .finish()
    }
}

impl Drop for OwnedOpGuard {
    fn drop(&mut self) {
        self.lock.release(self.token);
    }
}

pub fn try_acquire_owned(lock: &Arc<OpLock>, kind: OpKind) -> Result<OwnedOpGuard, OpConflict> {
    let token = lock.acquire_token(kind)?;
    Ok(OwnedOpGuard {
        lock: Arc::clone(lock),
        token,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_is_symmetric_exhaustive_and_blocks_self() {
        assert_eq!(OpKind::ALL.len(), OpKind::COUNT);
        for (i, &a) in OpKind::ALL.iter().enumerate() {
            assert_eq!(a.index(), i);
            assert_eq!(compat(a, a), BLK, "op {:?} must block itself", a);
            for &b in &OpKind::ALL {
                assert_eq!(
                    compat(a, b),
                    compat(b, a),
                    "matrix asymmetry for ({:?}, {:?})",
                    a,
                    b
                );
            }
        }
    }

    #[test]
    fn r5c6_cache_cleaning_blocks_shader_prep_and_active_cache_ops() {
        assert_eq!(OpKind::CacheCleaning.index(), 5);
        assert_eq!(OpKind::ShaderPrep.index(), 6);
        assert_eq!(OP_COMPAT_MATRIX[5][6], BLK);
        assert_eq!(OP_COMPAT_MATRIX[6][5], BLK);

        for blocked in [
            OpKind::Play,
            OpKind::Download,
            OpKind::VerifyRepair,
            OpKind::EngineUpdate,
            OpKind::CacheCleaning,
            OpKind::ShaderPrep,
            OpKind::Migration,
            OpKind::BackupRestore,
        ] {
            assert_eq!(
                compat(OpKind::CacheCleaning, blocked),
                BLK,
                "CacheCleaning must block {:?}",
                blocked
            );
        }
    }

    #[test]
    fn guard_allows_compatible_ops_and_releases_on_drop() {
        let lock = OpLock::new();
        let g_clean = lock.try_acquire(OpKind::CacheCleaning).unwrap();
        assert_eq!(
            lock.try_acquire(OpKind::ShaderPrep).unwrap_err(),
            OpConflict {
                requested: OpKind::ShaderPrep,
                blocked_by: OpKind::CacheCleaning,
            }
        );

        let g_mod = lock.try_acquire(OpKind::ModMutation).unwrap();
        assert!(lock.is_active(OpKind::CacheCleaning));
        assert!(lock.is_active(OpKind::ModMutation));

        drop(g_clean);
        let g_shader = lock.try_acquire(OpKind::ShaderPrep).unwrap();
        assert!(!lock.is_active(OpKind::CacheCleaning));
        assert!(lock.is_active(OpKind::ShaderPrep));

        drop(g_mod);
        drop(g_shader);
        assert!(lock.active_ops().is_empty());
    }

    #[test]
    fn guard_releases_on_panic_unwind() {
        let lock = OpLock::new();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = lock.try_acquire(OpKind::Migration).unwrap();
            assert!(lock.is_active(OpKind::Migration));
            panic!("simulated failure");
        }));
        assert!(res.is_err());
        assert!(lock.active_ops().is_empty());
        assert!(lock.try_acquire(OpKind::Play).is_ok());
    }
}
