use std::fs::File;
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;

use anyhow::ensure;
use sha2::{Digest, Sha256};
use veyrix_proto::{ElevatedPhase, ElevatedResultCode, WifiTarget};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::*;
use crate::portal::{Credentials, PORTAL_ORIGIN};
use crate::store::{Config, encrypt_credentials};
use crate::wifi;

const VERSION: u32 = 2;
const MAX_PAIR_FILE: usize = 64 * 1024;
const MAX_JOURNAL: usize = 4 * MAX_PAIR_FILE * 4 + 4096;
const MAX_BINARY: usize = 32 * 1024 * 1024;

type Hash = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    ConfigPrepared,
    ConfigCommitted,
    ScmApplying,
    ScmRestored,
    ScmCommitted,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pair {
    config: Option<Vec<u8>>,
    credentials: Option<Vec<u8>>,
}

impl Pair {
    fn read(store: &Store) -> Result<Self> {
        Ok(Self {
            config: read_private(store, &store.config_path(), MAX_PAIR_FILE)?,
            credentials: read_private(store, &store.cred_path(), MAX_PAIR_FILE)?,
        })
    }

    fn prepare(config: &Config, credentials: &Credentials) -> Result<Self> {
        config.validate()?;
        let pair = Self {
            config: Some(toml::to_string_pretty(config)?.into_bytes()),
            credentials: Some(encrypt_credentials(credentials)?),
        };
        ensure!(pair.has_complete_pair(), "配置或凭据密文超出事务大小限制");
        Ok(pair)
    }

    fn has_complete_pair(&self) -> bool {
        let valid = |data: &Option<Vec<u8>>| {
            data.as_ref()
                .is_some_and(|data| !data.is_empty() && data.len() <= MAX_PAIR_FILE)
        };
        valid(&self.config) && valid(&self.credentials)
    }

    fn apply(&self, store: &Store) -> Result<()> {
        for (path, value) in [
            (store.config_path(), &self.config),
            (store.cred_path(), &self.credentials),
        ] {
            store.verify_file(&path, false)?;
            if read_private(store, &path, MAX_PAIR_FILE)?.as_ref() == value.as_ref() {
                continue;
            }
            match value {
                Some(data) => atomic_write(&path, data)?,
                None => remove_file_if_present(&path)?,
            }
        }
        ensure!(Self::read(store)? == *self, "配置事务回读失败");
        Ok(())
    }

    fn recover_prepared(&self, next: &Self, store: &Store) -> Result<()> {
        let disk = Self::read(store)?;
        ensure!(
            (disk.config == self.config || disk.config == next.config)
                && (disk.credentials == self.credentials || disk.credentials == next.credentials),
            "配置或凭据不属于安装事务，已保留阻断日志"
        );
        self.apply(store)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    // Keep these v1 fields readable so older installs explicitly refuse v2.
    original: ServiceRestorePoint,
    modifying: bool,
    transaction_id: [u8; 16],
    phase: Phase,
    previous: Pair,
    prepared: Pair,
    previous_binary: Option<Hash>,
    payload: Hash,
}

impl Journal {
    fn load(store: &Store) -> Result<Option<Self>> {
        let path = store.install_journal_path();
        let Some(bytes) = read_private(store, &path, MAX_JOURNAL)? else {
            return Ok(None);
        };
        let journal: Self = serde_json::from_slice(&bytes).context("无法读取桌面安装日志")?;
        ensure!(
            journal.version == VERSION
                && !journal.original.existed
                && !journal.original.was_running
                && journal.original.had_previous_binary == journal.previous_binary.is_some()
                && journal.prepared.has_complete_pair(),
            "桌面安装日志不符合首次安装约束"
        );
        Ok(Some(journal))
    }

    fn save(&self, store: &Store) -> Result<()> {
        let path = store.install_journal_path();
        store.verify_file(&path, false)?;
        let data = serde_json::to_vec(self)?;
        ensure!(data.len() <= MAX_JOURNAL, "安装事务超出大小限制");
        atomic_write(&path, &data)
    }

    fn advance(&mut self, store: &Store, phase: Phase) -> Result<()> {
        let previous = (self.phase, self.modifying);
        self.phase = phase;
        self.modifying = matches!(phase, Phase::ScmApplying | Phase::ScmCommitted);
        if let Err(error) = self.save(store) {
            (self.phase, self.modifying) = previous;
            return Err(error);
        }
        Ok(())
    }

    fn verify_committed_pair(&self, store: &Store) -> Result<Config> {
        ensure!(Pair::read(store)? == self.prepared, "已提交配置代际已改变");
        let cfg = store.load_config()?.context("缺少已提交配置")?;
        store.load_credentials()?.context("缺少已提交凭据")?;
        Ok(cfg)
    }
}

pub(crate) fn resolve_target(target: &WifiTarget) -> Result<Option<wifi::WifiProfile>> {
    let candidate = wifi::parse_guid(&target.interface_id)?;
    Ok(wifi::list_profiles()?.into_iter().find(|profile| {
        profile.all_users
            && profile.name == target.profile_name
            && wifi::parse_guid(&profile.interface_id).is_ok_and(|guid| {
                (guid.data1, guid.data2, guid.data3, guid.data4)
                    == (
                        candidate.data1,
                        candidate.data2,
                        candidate.data3,
                        candidate.data4,
                    )
            })
    }))
}

pub(crate) fn enable_guard(
    store: &Store,
    target: &WifiTarget,
    credentials: Option<Credentials>,
    progress: &mut impl FnMut(ElevatedPhase),
) -> Result<ElevatedResultCode> {
    ensure!(
        store.is_default_production_location(),
        "安装必须使用固定数据目录"
    );
    let Ok(_lease) = InstallLease::acquire() else {
        return Ok(ElevatedResultCode::Busy);
    };
    if interlock::legacy_service_conflict().is_some() {
        return Ok(ElevatedResultCode::LegacyConflict);
    }
    if matches!(query_service_state(SERVICE_NAME), ScmState::NotInstalled) {
        store.ensure_dirs()?;
    } else if !store.has_install_journal()? {
        return Ok(ElevatedResultCode::NeedsAdministratorReview);
    }

    let install_dir = PathBuf::from(INSTALL_DIR);
    let mut ops = Win32ScmOps {
        store,
        target_exe: install_dir.join(EXE_NAME),
        backup_exe: install_dir.join(format!("{EXE_NAME}.bak")),
        install_dir,
        current_exe: std::env::current_exe()?,
        install_pins: Vec::new(),
    };
    ops.prepare_storage_and_acls()?;

    let source_guard = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&ops.current_exe)?;
    let source = read_bounded(source_guard.try_clone()?, MAX_BINARY)?;
    let source_hash = hash(&source);
    let mut recovered = Journal::load(store)?;
    if let Some(journal) = recovered.as_mut() {
        ensure!(journal.payload == source_hash, "安装事务与当前载荷不匹配");
        match journal.phase {
            Phase::ConfigPrepared => {
                let _guardian = interlock::lock_idle_guardian()?;
                let _state = store.wait_for_guard_state_lock()?;
                ensure!(
                    !ops.snapshot_existing()?.existed,
                    "配置准备阶段发现未知服务"
                );
                journal
                    .previous
                    .recover_prepared(&journal.prepared, store)?;
                ops.clear_journal()?;
                recovered = None;
            }
            Phase::ScmApplying => restore_first_install(&mut ops, journal)?,
            Phase::ScmCommitted => {
                journal.verify_committed_pair(store)?;
                verify_installed(&ops, journal)?;
                if !ops.snapshot_existing()?.was_running {
                    let _guardian = interlock::lock_idle_guardian()?;
                    ops.start_and_wait_running(true)?;
                }
                ops.clear_journal()?;
                return Ok(ElevatedResultCode::Applied);
            }
            Phase::ConfigCommitted | Phase::ScmRestored => {}
        }
    }

    let Some(profile) = resolve_target(target)? else {
        return Ok(ElevatedResultCode::WifiChanged);
    };
    let guardian = interlock::lock_idle_guardian()?;
    let state = store.wait_for_guard_state_lock()?;
    let snapshot = ops.snapshot_existing()?;
    ensure!(!snapshot.existed, "首次安装发现既有服务");

    let mut journal = match recovered {
        Some(journal) => {
            let cfg = journal.verify_committed_pair(store)?;
            if cfg.interface_id != profile.interface_id || cfg.wifi_profile != profile.name {
                return Ok(ElevatedResultCode::WifiChanged);
            }
            if credentials.is_some() {
                return Ok(ElevatedResultCode::SavedButServiceUnavailable);
            }
            ensure!(
                file_hash(&ops.target_exe)? == journal.previous_binary,
                "现有安装文件已变化"
            );
            journal
        }
        None => {
            let Some(credentials) = credentials else {
                return Ok(ElevatedResultCode::InvalidRequest);
            };
            let config = Config {
                enabled: true,
                interface_id: profile.interface_id,
                wifi_profile: profile.name,
                reclaim_other_profiles: true,
                ignore_profiles: Vec::new(),
                allow_active_disconnect: false,
                keep_awake_on_ac: true,
                portal_origin: PORTAL_ORIGIN.into(),
            };
            let previous_binary = file_hash(&ops.target_exe)?;
            ensure!(
                snapshot.had_previous_binary == previous_binary.is_some(),
                "首次安装的二进制快照已改变"
            );
            if previous_binary.is_some() {
                ops.backup_binary()?;
                ensure!(
                    file_hash(&ops.backup_exe)? == previous_binary,
                    "备份二进制回读失败"
                );
            }
            let mut transaction_id = [0; 16];
            getrandom::fill(&mut transaction_id)
                .map_err(|_| anyhow::anyhow!("无法生成事务标识"))?;
            let mut journal = Journal {
                version: VERSION,
                original: (&snapshot).into(),
                modifying: false,
                transaction_id,
                phase: Phase::ConfigPrepared,
                previous: Pair::read(store)?,
                prepared: Pair::prepare(&config, &credentials)?,
                previous_binary,
                payload: source_hash,
            };
            progress(ElevatedPhase::SavingConfiguration);
            journal.save(store)?;
            journal.prepared.apply(store)?;
            journal.verify_committed_pair(store)?;
            journal.advance(store, Phase::ConfigCommitted)?;
            journal
        }
    };

    journal.advance(store, Phase::ScmApplying)?;
    drop(state);
    progress(ElevatedPhase::InstallingService);
    let result = (|| -> Result<()> {
        ops.copy_new_binary()?;
        ensure!(
            file_hash(&ops.target_exe)? == Some(source_hash),
            "安装载荷回读失败"
        );
        ops.apply_service_config(false, ServiceStartType::OnDemand)?;
        ops.apply_description(SERVICE_DESCRIPTION)?;
        ops.apply_failure_actions(default_failure_actions())?;
        ops.apply_service_config(true, ServiceStartType::AutoStart)?;
        verify_installed(&ops, &journal)?;
        progress(ElevatedPhase::CheckingService);
        ops.start_and_wait_running(true)?;
        journal.advance(store, Phase::ScmCommitted)?;
        Ok(())
    })();
    drop(guardian);
    drop(source_guard);

    if result.is_err() {
        restore_first_install(&mut ops, &mut journal)?;
        return Ok(ElevatedResultCode::SavedButServiceUnavailable);
    }
    ops.clear_journal()?;
    Ok(ElevatedResultCode::Applied)
}

fn verify_service_target(ops: &Win32ScmOps<'_>, snap: &ScmConfigSnapshot) -> Result<()> {
    let expected = format!("\"{}\" service", ops.target_exe.display());
    ensure!(
        snap.existed
            && snap.service_type == ServiceType::OWN_PROCESS
            && snap
                .raw_binary_path
                .to_string_lossy()
                .eq_ignore_ascii_case(&expected),
        "服务配置与桌面安装事务不一致"
    );
    Ok(())
}

fn verify_installed(ops: &Win32ScmOps<'_>, journal: &Journal) -> Result<()> {
    let snap = ops.snapshot_existing()?;
    verify_service_target(ops, &snap)?;
    ensure!(
        snap.start_type == ServiceStartType::AutoStart
            && file_hash(&ops.target_exe)? == Some(journal.payload),
        "已安装服务未通过回读"
    );
    Ok(())
}

fn restore_first_install(ops: &mut Win32ScmOps<'_>, journal: &mut Journal) -> Result<()> {
    journal.verify_committed_pair(ops.store)?;
    let snap = ops.snapshot_existing()?;
    if snap.existed {
        verify_service_target(ops, &snap)?;
        ops.stop_service_for_rollback()?;
        ops.apply_service_config(true, ServiceStartType::Disabled)?;
    }
    let _guardian = interlock::lock_idle_guardian()?;
    let _state = ops.store.wait_for_guard_state_lock()?;
    journal.verify_committed_pair(ops.store)?;
    let installed = file_hash(&ops.target_exe)?;
    ensure!(
        installed == journal.previous_binary || installed == Some(journal.payload),
        "当前二进制与安装事务不一致"
    );
    if snap.existed {
        ops.delete_created_service()?;
    }
    if installed != journal.previous_binary {
        if journal.previous_binary.is_some() {
            ensure!(
                file_hash(&ops.backup_exe)? == journal.previous_binary,
                "旧版二进制备份已变化"
            );
            ops.restore_binary_from_backup()?;
        } else {
            ops.remove_new_binary()?;
        }
    }
    ensure!(
        !ops.snapshot_existing()?.existed && file_hash(&ops.target_exe)? == journal.previous_binary,
        "首次安装回滚尚未完成"
    );
    journal.advance(ops.store, Phase::ScmRestored)
}

fn read_private(store: &Store, path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    store.verify_file(path, false)?;
    match File::open(path) {
        Ok(file) => Ok(Some(read_bounded(file, limit)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn read_bounded(file: File, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "事务文件超出大小限制");
    Ok(bytes)
}

fn file_hash(path: &Path) -> Result<Option<Hash>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    verify_regular_object(path)?;
    verify_object_acl(path, true, false)?;
    Ok(Some(hash(&read_bounded(File::open(path)?, MAX_BINARY)?)))
}

fn hash(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}

pub(crate) fn verify_current_install(store: &Store) -> Result<()> {
    let install_dir = PathBuf::from(INSTALL_DIR);
    let target_exe = install_dir.join(EXE_NAME);
    let source = std::env::current_exe()?;
    let _pins = [
        pin_directory(install_dir.parent().context("缺少安装父目录")?)?,
        pin_directory(&install_dir)?,
    ];
    crate::store::require_privileged_owner(&install_dir)?;
    verify_directory_acl(&install_dir, true)?;
    let ops = Win32ScmOps {
        store,
        backup_exe: install_dir.join(format!("{EXE_NAME}.bak")),
        current_exe: source.clone(),
        install_dir,
        target_exe,
        install_pins: Vec::new(),
    };
    verify_service_target(&ops, &ops.snapshot_existing()?)?;
    let source_hash = hash(&read_bounded(File::open(source)?, MAX_BINARY)?);
    ensure!(
        file_hash(&ops.target_exe)? == Some(source_hash),
        "当前服务的核心版本不匹配"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).unwrap();
        let root = std::env::temp_dir().join(format!(
            "veyrix-transaction-{:032x}",
            u128::from_be_bytes(id)
        ));
        let store = Store::at(root);
        store.ensure_dirs().unwrap();
        store
    }

    #[test]
    fn prepared_transaction_restores_the_pair_after_the_first_file_is_replaced() {
        let store = store();
        let previous = Pair {
            config: Some(b"old configuration".to_vec()),
            credentials: None,
        };
        let prepared = Pair {
            config: Some(b"new configuration".to_vec()),
            credentials: Some(b"dpapi ciphertext".to_vec()),
        };
        previous.apply(&store).unwrap();
        atomic_write(&store.config_path(), b"new configuration").unwrap();
        previous.recover_prepared(&prepared, &store).unwrap();
        assert!(Pair::read(&store).unwrap() == previous);
        fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn prepared_transaction_retains_unknown_generation_and_its_blocking_log() {
        let store = store();
        let previous = Pair {
            config: None,
            credentials: None,
        };
        let prepared = Pair {
            config: Some(b"new configuration".to_vec()),
            credentials: Some(b"dpapi ciphertext".to_vec()),
        };
        atomic_write(&store.install_journal_path(), b"prepared marker").unwrap();
        atomic_write(&store.config_path(), b"unrelated configuration").unwrap();
        assert!(previous.recover_prepared(&prepared, &store).is_err());
        assert!(store.has_install_journal().unwrap());
        assert_eq!(
            fs::read(store.config_path()).unwrap(),
            b"unrelated configuration"
        );
        fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn v2_retains_the_legacy_blocking_path_through_all_five_phases() {
        let store = store();
        let mut journal = Journal {
            version: VERSION,
            original: (&ScmConfigSnapshot::fresh_install(false)).into(),
            modifying: false,
            transaction_id: [42; 16],
            phase: Phase::ConfigPrepared,
            previous: Pair {
                config: None,
                credentials: None,
            },
            prepared: Pair {
                config: Some(b"configuration".to_vec()),
                credentials: Some(b"dpapi ciphertext".to_vec()),
            },
            previous_binary: None,
            payload: [7; 32],
        };
        for phase in [
            Phase::ConfigPrepared,
            Phase::ConfigCommitted,
            Phase::ScmApplying,
            Phase::ScmRestored,
            Phase::ScmCommitted,
        ] {
            journal.advance(&store, phase).unwrap();
            assert!(store.has_install_journal().unwrap());
            assert_eq!(Journal::load(&store).unwrap().unwrap().phase, phase);
            let v1: InstallJournal =
                serde_json::from_slice(&fs::read(store.install_journal_path()).unwrap()).unwrap();
            assert_eq!(v1.version, 2);
        }
        fs::remove_dir_all(store.root()).unwrap();
    }
}
