//! Proposed sibling of channel_bindings in store/local_runs.
//! The authenticated desktop owner previews and explicitly confirms a grant.
//! A worker may resolve the frozen scope after independently admitting a task.

use std::error::Error;
use std::fs;
use std::path::{Component, Path};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{channel_bindings, channel_session_profiles, LocalRunLedger};
use crate::channels::contracts::{
    require_identifier, ChannelAction, ChannelRealm, EndpointBinding,
};
use crate::channels::local_identity::LocalChannelIdentity;
use crate::workspace_registry::Registry;

type StoreResult<T> = Result<T, Box<dyn Error>>;

pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_personal_workspace_grants(
            grant_id TEXT PRIMARY KEY,
            instance_id TEXT NOT NULL REFERENCES channel_instances(instance_id),
            installation_id TEXT NOT NULL,
            local_principal_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            revoked_at INTEGER,
            scope_json TEXT NOT NULL,
            CHECK((revision=1 AND revoked_at IS NULL)
                OR (revision=2 AND revoked_at IS NOT NULL AND revoked_at>=0))
        );",
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceOperationClass {
    ReadOnly,
    CandidateOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceGrantRef {
    pub(crate) grant_id: String,
    pub(crate) revision: u64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrozenWorkspaceScope {
    instance_generation: u64,
    endpoint: EndpointBinding,
    project_id: String,
    workspace_id: String,
    workspace_root: RegisteredRoot,
    operation: WorkspaceOperationClass,
    issued_at: i64,
    expires_at: i64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredRoot {
    canonical_path: String,
    directory_identity: String,
}

/// Keep this host-created preview intact through confirmation. A retry of the
/// same preview can return the original receipt while the grant is still live.
pub(crate) struct WorkspaceGrantDraft {
    reference: WorkspaceGrantRef,
    owner: LocalChannelIdentity,
    scope: FrozenWorkspaceScope,
}

impl WorkspaceGrantDraft {
    pub(crate) fn canonical_root(&self) -> &str {
        &self.scope.workspace_root.canonical_path
    }
}

struct Row {
    revision: u64,
    revoked_at: Option<i64>,
    scope: FrozenWorkspaceScope,
}

impl LocalRunLedger {
    /// Pass the live owner identity, an endpoint read by the trusted host, and
    /// the current local Registry. The preview gives the user the actual root
    /// that will be granted. Retain the draft and original expiry across retry.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_channel_workspace_grant(
        &self,
        owner: &LocalChannelIdentity,
        endpoint: &EndpointBinding,
        instance_generation: u64,
        registry: &Registry,
        project_id: &str,
        workspace_id: &str,
        operation: WorkspaceOperationClass,
        now: i64,
        expires_at: i64,
    ) -> StoreResult<WorkspaceGrantDraft> {
        if now < 0 || expires_at <= now {
            return Err("CHANNEL_WORKSPACE_GRANT_TIME_INVALID".into());
        }
        let workspace_root = registered_root(registry, project_id, workspace_id)?;
        let scope = FrozenWorkspaceScope {
            instance_generation,
            endpoint: endpoint.clone(),
            project_id: project_id.into(),
            workspace_id: workspace_id.into(),
            workspace_root,
            operation,
            issued_at: now,
            expires_at,
        };
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        check_route(self, &tx, owner, &scope, now)?;
        tx.commit()?;
        Ok(WorkspaceGrantDraft {
            reference: WorkspaceGrantRef {
                grant_id: format!("workspace-grant-{:032x}", rand::random::<u128>()),
                revision: 1,
            },
            owner: owner.clone(),
            scope,
        })
    }

    /// Call only after the local owner confirms the exact preview. Reload the
    /// Registry for this call. Route identity and insertion share a transaction.
    pub(crate) fn issue_confirmed_channel_workspace_grant(
        &self,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        draft: &WorkspaceGrantDraft,
        now: i64,
    ) -> StoreResult<WorkspaceGrantRef> {
        if draft.owner != *owner {
            return Err("CHANNEL_WORKSPACE_GRANT_OWNER_MISMATCH".into());
        }
        let scope = &draft.scope;
        check_scope(scope, registry, now)?;
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_route(self, &tx, owner, scope, now)?;
        if let Some(record) = read_owned(&tx, owner, &draft.reference)? {
            if record.revision != draft.reference.revision
                || record.revoked_at.is_some()
                || record.scope != *scope
            {
                return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
            }
        } else {
            tx.execute(
                "INSERT INTO channel_personal_workspace_grants
                 (grant_id,instance_id,installation_id,local_principal_id,revision,scope_json)
                 VALUES (?1,?2,?3,?4,1,?5)",
                params![
                    draft.reference.grant_id,
                    scope.endpoint.instance_id,
                    owner.installation_id,
                    owner.local_principal_id,
                    serde_json::to_string(scope)?
                ],
            )?;
        }
        tx.commit()?;
        Ok(draft.reference.clone())
    }

    /// Check a frozen grant at use time. The worker supplies a host-resolved
    /// endpoint and requested class. Registry input must be freshly loaded.
    /// The returned root is a scope fact. Task admission and runtime permissions
    /// are established by their respective host services.
    pub(crate) fn resolve_channel_workspace_grant(
        &self,
        owner: &LocalChannelIdentity,
        reference: &WorkspaceGrantRef,
        endpoint: &EndpointBinding,
        instance_generation: u64,
        registry: &Registry,
        operation: WorkspaceOperationClass,
        now: i64,
    ) -> StoreResult<String> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        let root = resolve_channel_workspace_grant_on(
            self,
            &tx,
            owner,
            reference,
            endpoint,
            instance_generation,
            registry,
            operation,
            now,
        )?;
        tx.commit()?;
        Ok(root)
    }

    /// Owner may revoke a stale-route or expired grant. An exact retry is
    /// harmless. Grant ids are never reused and the issued record is immutable.
    pub(crate) fn revoke_channel_workspace_grant(
        &self,
        owner: &LocalChannelIdentity,
        reference: &WorkspaceGrantRef,
        now: i64,
    ) -> StoreResult<WorkspaceGrantRef> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row =
            read_owned(&tx, owner, reference)?.ok_or("CHANNEL_WORKSPACE_GRANT_UNAVAILABLE")?;
        if reference.revision != 1 || now < row.scope.issued_at {
            return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
        }
        if row.revision == reference.revision {
            let changed = tx.execute(
                "UPDATE channel_personal_workspace_grants SET revision=2, revoked_at=?1
                 WHERE grant_id=?2 AND installation_id=?3 AND local_principal_id=?4
                   AND revision=1 AND revoked_at IS NULL",
                params![
                    now,
                    reference.grant_id,
                    owner.installation_id,
                    owner.local_principal_id
                ],
            )?;
            if changed != 1 {
                return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
            }
        } else if row.revision != 2 || row.revoked_at.is_none_or(|at| now < at) {
            return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
        }
        tx.commit()?;
        Ok(WorkspaceGrantRef {
            grant_id: reference.grant_id.clone(),
            revision: 2,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_channel_workspace_grant_on(
    ledger: &LocalRunLedger,
    tx: &rusqlite::Transaction<'_>,
    owner: &LocalChannelIdentity,
    reference: &WorkspaceGrantRef,
    endpoint: &EndpointBinding,
    instance_generation: u64,
    registry: &Registry,
    operation: WorkspaceOperationClass,
    now: i64,
) -> StoreResult<String> {
    let (root, _) = resolve_channel_workspace_scope_on(
        ledger,
        tx,
        owner,
        reference,
        endpoint,
        instance_generation,
        registry,
        Some(operation),
        now,
    )?;
    Ok(root)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_channel_workspace_scope_on(
    ledger: &LocalRunLedger,
    tx: &rusqlite::Transaction<'_>,
    owner: &LocalChannelIdentity,
    reference: &WorkspaceGrantRef,
    endpoint: &EndpointBinding,
    instance_generation: u64,
    registry: &Registry,
    required_operation: Option<WorkspaceOperationClass>,
    now: i64,
) -> StoreResult<(String, WorkspaceOperationClass)> {
    let row = read_owned(tx, owner, reference)?.ok_or("CHANNEL_WORKSPACE_GRANT_UNAVAILABLE")?;
    if row.revision != reference.revision
        || row.revoked_at.is_some()
        || row.scope.endpoint != *endpoint
        || row.scope.instance_generation != instance_generation
        || required_operation.is_some_and(|operation| row.scope.operation != operation)
    {
        return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
    }
    check_route(ledger, tx, owner, &row.scope, now)?;
    check_scope(&row.scope, registry, now)?;
    Ok((row.scope.workspace_root.canonical_path, row.scope.operation))
}

pub(super) fn native_candidate_grant_identity(
    connection: &Connection,
    owner: &LocalChannelIdentity,
    reference: &WorkspaceGrantRef,
    endpoint: &EndpointBinding,
    generation: u64,
) -> StoreResult<(String, String, String)> {
    let row =
        read_owned(connection, owner, reference)?.ok_or("CHANNEL_WORKSPACE_GRANT_UNAVAILABLE")?;
    if reference.revision != 1
        || row.scope.operation != WorkspaceOperationClass::CandidateOnly
        || row.scope.endpoint != *endpoint
        || row.scope.instance_generation != generation
    {
        return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
    }
    Ok((
        row.scope.project_id,
        row.scope.workspace_id,
        row.scope.workspace_root.canonical_path,
    ))
}

fn read_owned(
    connection: &Connection,
    owner: &LocalChannelIdentity,
    reference: &WorkspaceGrantRef,
) -> StoreResult<Option<Row>> {
    let row = connection.query_row(
        "SELECT instance_id,revision,revoked_at,scope_json FROM channel_personal_workspace_grants
         WHERE grant_id=?1 AND installation_id=?2 AND local_principal_id=?3",
        params![reference.grant_id, owner.installation_id, owner.local_principal_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?,
                  row.get::<_, Option<i64>>(2)?, row.get::<_, String>(3)?)),
    ).optional()?;
    row.map(|(instance_id, revision, revoked_at, scope_json)| {
        let scope: FrozenWorkspaceScope = serde_json::from_str(&scope_json)?;
        if scope.endpoint.instance_id != instance_id {
            return Err("CHANNEL_WORKSPACE_GRANT_RECORD_INVALID".into());
        }
        Ok(Row {
            revision,
            revoked_at,
            scope,
        })
    })
    .transpose()
}

fn check_route(
    ledger: &LocalRunLedger,
    connection: &Connection,
    owner: &LocalChannelIdentity,
    scope: &FrozenWorkspaceScope,
    now: i64,
) -> StoreResult<()> {
    let expected = &scope.endpoint;
    let instance = channel_bindings::required_instance(connection, &expected.instance_id)?;
    if !instance.enabled
        || instance.realm != ChannelRealm::Personal
        || instance.installation_id != owner.installation_id
        || instance.generation != scope.instance_generation
        || expected.realm != ChannelRealm::Personal
        || expected.external_thread_id.is_some()
        || expected.workspace_ref.is_some()
    {
        return Err("CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED".into());
    }
    let endpoint = channel_bindings::read_endpoint(
        connection,
        &expected.instance_id,
        &expected.external_conversation_id,
        None,
        &expected.external_sender_id,
    )?;
    let principal = channel_bindings::read_principal(
        connection,
        &expected.instance_id,
        &expected.principal_binding_id,
    )?
    .ok_or("CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED")?;
    if endpoint.as_ref() != Some(expected)
        || principal.local_principal_id != owner.local_principal_id
        || principal.external_sender_id != expected.external_sender_id
        || principal.realm != ChannelRealm::Personal
        || principal.revision != expected.principal_binding_revision
        || principal.delegated_user_id.is_some()
        || !principal.allowed_actions.contains(&ChannelAction::Chat)
        || principal.revoked
        || principal.expires_at.is_some_and(|expiry| expiry <= now)
    {
        return Err("CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED".into());
    }
    if channel_session_profiles::read_owned_profile(
        ledger,
        connection,
        &expected.managed_session_id,
        &owner.installation_id,
        &owner.local_principal_id,
    )?
    .is_none()
    {
        return Err("CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED".into());
    }
    Ok(())
}

fn check_scope(scope: &FrozenWorkspaceScope, registry: &Registry, now: i64) -> StoreResult<()> {
    if now < scope.issued_at || scope.expires_at <= now {
        return Err("CHANNEL_WORKSPACE_GRANT_EXPIRED_OR_CLOCK_CHANGED".into());
    }
    if registered_root(registry, &scope.project_id, &scope.workspace_id)? != scope.workspace_root {
        return Err("CHANNEL_WORKSPACE_GRANT_REGISTRATION_CHANGED".into());
    }
    Ok(())
}

fn registered_root(
    registry: &Registry,
    project_id: &str,
    workspace_id: &str,
) -> StoreResult<RegisteredRoot> {
    require_identifier("PROJECT_ID", project_id)?;
    require_identifier("WORKSPACE_ID", workspace_id)?;
    if registry
        .projects
        .iter()
        .filter(|project| project.id == project_id)
        .count()
        != 1
    {
        return Err("CHANNEL_WORKSPACE_GRANT_REGISTRATION_UNAVAILABLE".into());
    }
    let mut registrations = registry
        .workspaces
        .iter()
        .filter(|entry| entry.id == workspace_id);
    let entry = registrations
        .next()
        .filter(|entry| entry.project_id == project_id)
        .ok_or("CHANNEL_WORKSPACE_GRANT_REGISTRATION_UNAVAILABLE")?;
    if registrations.next().is_some() {
        return Err("CHANNEL_WORKSPACE_GRANT_REGISTRATION_UNAVAILABLE".into());
    }
    let path = Path::new(&entry.path);
    if !path.is_absolute()
        || path.parent().is_none()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err("CHANNEL_WORKSPACE_GRANT_ROOT_INVALID".into());
    }
    directory_root(path)
}

#[cfg(windows)]
fn directory_root(path: &Path) -> StoreResult<RegisteredRoot> {
    Ok(pin_directory(path)?.root)
}

/// Maintains the reviewed directory chain against replacement while reading inputs.
#[cfg(windows)]
pub(super) struct PinnedDirectory {
    root: RegisteredRoot,
    _ancestors: Vec<fs::File>,
}

#[cfg(windows)]
impl PinnedDirectory {
    pub(super) fn path(&self) -> &Path {
        Path::new(&self.root.canonical_path)
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(super) fn pin_read_only_channel_workspace_grant_on(
    ledger: &LocalRunLedger,
    tx: &rusqlite::Transaction<'_>,
    owner: &LocalChannelIdentity,
    reference: &WorkspaceGrantRef,
    endpoint: &EndpointBinding,
    instance_generation: u64,
    registry: &Registry,
    now: i64,
) -> StoreResult<PinnedDirectory> {
    let path = resolve_channel_workspace_grant_on(
        ledger,
        tx,
        owner,
        reference,
        endpoint,
        instance_generation,
        registry,
        WorkspaceOperationClass::ReadOnly,
        now,
    )?;
    let row = read_owned(tx, owner, reference)?.ok_or("CHANNEL_WORKSPACE_GRANT_UNAVAILABLE")?;
    let pinned = pin_directory(Path::new(&path))?;
    if pinned.root != row.scope.workspace_root {
        return Err("CHANNEL_WORKSPACE_GRANT_REGISTRATION_CHANGED".into());
    }
    Ok(pinned)
}

#[cfg(windows)]
pub(super) fn pin_directory(path: &Path) -> StoreResult<PinnedDirectory> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };

    let invalid = "CHANNEL_WORKSPACE_GRANT_ROOT_INVALID";
    let unavailable = "CHANNEL_WORKSPACE_GRANT_ROOT_UNAVAILABLE";
    if !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
        || path.components().any(|part| match part {
            Component::Normal(name) => name.to_str().is_none_or(|name| {
                name.ends_with(['.', ' '])
                    || name.contains([':', '<', '>', '"', '|', '?', '*'])
                    || name.chars().any(char::is_control)
            }),
            _ => false,
        })
    {
        return Err(invalid.into());
    }
    let ancestors = path.ancestors().collect::<Vec<_>>();
    let drive = ancestors
        .last()
        .ok_or(invalid)?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    // SAFETY: drive points to a live, null-terminated UTF-16 root string.
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != 3 {
        return Err(invalid.into());
    }
    let mut directories = Vec::with_capacity(ancestors.len());
    for ancestor in ancestors.into_iter().rev() {
        let directory = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(ancestor)
            .map_err(|_| unavailable)?;
        let metadata = directory.metadata().map_err(|_| unavailable)?;
        if !metadata.is_dir() || is_reparse(&metadata) {
            return Err(invalid.into());
        }
        directories.push(directory);
    }
    let directory = directories.last().ok_or(invalid)?;
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: the live File owns the handle; the output holds an entire FILE_ID_INFO.
    let found = unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle() as _,
            FileIdInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if found == 0 {
        return Err(unavailable.into());
    }
    // SAFETY: a successful GetFileInformationByHandleEx initialized the buffer.
    let info = unsafe { info.assume_init() };
    let canonical = path.canonicalize().map_err(|_| unavailable)?;
    let canonical_path =
        crate::workspace_registry::normalize_path(canonical.to_str().ok_or(invalid)?)
            .map_err(|_| invalid)?;
    if canonical_path.starts_with("//") {
        return Err(invalid.into());
    }
    Ok(PinnedDirectory {
        root: RegisteredRoot {
            canonical_path,
            directory_identity: format!(
                "windows:{:016x}:{:032x}",
                info.VolumeSerialNumber,
                u128::from_le_bytes(info.FileId.Identifier),
            ),
        },
        _ancestors: directories,
    })
}

#[cfg(unix)]
fn directory_root(path: &Path) -> StoreResult<RegisteredRoot> {
    use std::os::unix::fs::MetadataExt;

    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)
            .map_err(|_| "CHANNEL_WORKSPACE_GRANT_ROOT_UNAVAILABLE")?;
        if !metadata.is_dir() || is_reparse(&metadata) {
            return Err("CHANNEL_WORKSPACE_GRANT_ROOT_INVALID".into());
        }
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| "CHANNEL_WORKSPACE_GRANT_ROOT_UNAVAILABLE")?;
    let metadata = fs::symlink_metadata(&canonical)?;
    Ok(RegisteredRoot {
        canonical_path: canonical
            .to_str()
            .ok_or("CHANNEL_WORKSPACE_GRANT_ROOT_INVALID")?
            .to_owned(),
        directory_identity: format!("unix:{:016x}:{:016x}", metadata.dev(), metadata.ino()),
    })
}

#[cfg(not(any(unix, windows)))]
fn directory_root(_path: &Path) -> StoreResult<RegisteredRoot> {
    Err("CHANNEL_WORKSPACE_GRANT_ROOT_UNSUPPORTED".into())
}

#[cfg(any(unix, windows))]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{ChannelInstance, PrincipalBinding};
    use crate::workspace_registry::{RegistryProject, RegistryWorkspace};
    use std::path::PathBuf;

    const SESSION: &str = "managed:10000000-0000-4000-8000-000000000001";
    const PROJECT: &str = "project-a";
    const WORKSPACE: &str = "workspace-a";
    const EXPIRES_AT: i64 = 40;

    struct Fixture {
        dir: PathBuf,
        ledger: LocalRunLedger,
        registry: Registry,
        owner: LocalChannelIdentity,
        instance: ChannelInstance,
        principal: PrincipalBinding,
        endpoint: EndpointBinding,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("hig-{:016x}", rand::random::<u64>()));
            let workspace = dir.join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            let ledger = LocalRunLedger::new(dir.join("local-runs.sqlite3"));
            migrate(&ledger.connection().unwrap()).unwrap();
            migrate(&ledger.connection().unwrap()).unwrap();

            let owner = LocalChannelIdentity {
                installation_id: "install-a".into(),
                local_principal_id: "verified-owner-a".into(),
            };
            let instance = ChannelInstance {
                instance_id: "personal-test-a".into(),
                installation_id: owner.installation_id.clone(),
                provider_id: "test.transport".into(),
                external_account_id: "account-a".into(),
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: true,
                credential_handle: None,
            };
            let principal = PrincipalBinding {
                binding_id: "binding-a".into(),
                instance_id: instance.instance_id.clone(),
                external_sender_id: "sender-a".into(),
                local_principal_id: owner.local_principal_id.clone(),
                delegated_user_id: None,
                realm: ChannelRealm::Personal,
                permitted_workspaces: vec![],
                allowed_actions: vec![ChannelAction::Chat],
                revision: 1,
                expires_at: None,
                revoked: false,
            };
            let endpoint = EndpointBinding {
                instance_id: instance.instance_id.clone(),
                external_conversation_id: "conversation-a".into(),
                external_thread_id: None,
                external_sender_id: principal.external_sender_id.clone(),
                principal_binding_id: principal.binding_id.clone(),
                principal_binding_revision: principal.revision,
                revision: 1,
                realm: ChannelRealm::Personal,
                managed_session_id: SESSION.into(),
                workspace_ref: None,
            };
            let registry = Registry {
                projects: vec![RegistryProject {
                    id: PROJECT.into(),
                    ..Default::default()
                }],
                workspaces: vec![RegistryWorkspace {
                    id: WORKSPACE.into(),
                    project_id: PROJECT.into(),
                    path: workspace.to_str().unwrap().into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            ledger.register_channel_instance(&instance).unwrap();
            ledger
                .put_channel_principal_binding(&principal, None)
                .unwrap();
            let intent = channel_session_profiles::PersonalChatCreateIntent {
                managed_session_id: SESSION.into(),
                installation_id: owner.installation_id.clone(),
                local_principal_id: owner.local_principal_id.clone(),
                policy_version: 7,
                policy_sha256: "c".repeat(64),
                create_binding: channel_session_profiles::test_personal_chat_binding(),
            };
            let request_id = "workspace-grant-chat-fixture";
            ledger
                .reserve_personal_chat_session_create(request_id, &intent)
                .unwrap();
            ledger
                .mark_personal_chat_native_created(
                    request_id,
                    &owner.installation_id,
                    &owner.local_principal_id,
                    "native-chat-a",
                )
                .unwrap();
            ledger
                .finish_personal_chat_session_create(
                    request_id,
                    &owner.installation_id,
                    &owner.local_principal_id,
                )
                .unwrap();
            let proof =
                channel_bindings::TrustedChannelSessionOwnership::from_verified_host_operation(
                    &instance,
                    &principal,
                    &endpoint,
                    "host-operation:grant-fixture",
                )
                .unwrap();
            ledger
                .put_channel_endpoint_binding(&endpoint, None, &proof)
                .unwrap();
            Self {
                dir,
                ledger,
                registry,
                owner,
                instance,
                principal,
                endpoint,
            }
        }

        fn preview(&self) -> WorkspaceGrantDraft {
            self.ledger
                .prepare_channel_workspace_grant(
                    &self.owner,
                    &self.endpoint,
                    self.instance.generation,
                    &self.registry,
                    PROJECT,
                    WORKSPACE,
                    WorkspaceOperationClass::ReadOnly,
                    10,
                    EXPIRES_AT,
                )
                .unwrap()
        }

        fn issue(&self, draft: &WorkspaceGrantDraft) -> WorkspaceGrantRef {
            self.ledger
                .issue_confirmed_channel_workspace_grant(&self.owner, &self.registry, draft, 11)
                .unwrap()
        }

        fn resolve(&self, reference: &WorkspaceGrantRef, now: i64) -> StoreResult<String> {
            self.ledger.resolve_channel_workspace_grant(
                &self.owner,
                reference,
                &self.endpoint,
                self.instance.generation,
                &self.registry,
                WorkspaceOperationClass::ReadOnly,
                now,
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let temp_dir = std::env::temp_dir();
            if self.dir.parent() == Some(temp_dir.as_path()) {
                let _ = fs::remove_dir_all(&self.dir);
            }
        }
    }

    #[test]
    fn preview_does_not_grant_and_confirmation_replay_survives_reopen() {
        let fixture = Fixture::new();
        let draft = fixture.preview();
        assert_eq!(
            fixture
                .resolve(&draft.reference, 10)
                .unwrap_err()
                .to_string(),
            "CHANNEL_WORKSPACE_GRANT_UNAVAILABLE"
        );
        let reference = fixture.issue(&draft);
        let reopened = LocalRunLedger::new(fixture.dir.join("local-runs.sqlite3"));
        let replay = reopened
            .issue_confirmed_channel_workspace_grant(&fixture.owner, &fixture.registry, &draft, 12)
            .unwrap();
        assert_eq!(replay, reference);
        assert_eq!(
            fixture.resolve(&reference, 12).unwrap(),
            draft.canonical_root()
        );
        let binding = reopened.get_session_binding(SESSION).unwrap().unwrap();
        assert!(binding.workspace_ref.is_none());
        assert!(binding.project_id.is_none());
    }

    #[test]
    fn grant_rejects_another_installation_owner_or_operation_and_expires_at_boundary() {
        let fixture = Fixture::new();
        let draft = fixture.preview();
        let reference = fixture.issue(&draft);
        for owner in [
            LocalChannelIdentity {
                installation_id: "other-installation".into(),
                ..fixture.owner.clone()
            },
            LocalChannelIdentity {
                local_principal_id: "other-owner".into(),
                ..fixture.owner.clone()
            },
        ] {
            let denied = fixture
                .ledger
                .issue_confirmed_channel_workspace_grant(&owner, &fixture.registry, &draft, 12)
                .unwrap_err();
            assert_eq!(denied.to_string(), "CHANNEL_WORKSPACE_GRANT_OWNER_MISMATCH");
            let denied = fixture
                .ledger
                .resolve_channel_workspace_grant(
                    &owner,
                    &reference,
                    &fixture.endpoint,
                    1,
                    &fixture.registry,
                    WorkspaceOperationClass::ReadOnly,
                    12,
                )
                .unwrap_err();
            assert_eq!(denied.to_string(), "CHANNEL_WORKSPACE_GRANT_UNAVAILABLE");
            assert!(fixture
                .ledger
                .revoke_channel_workspace_grant(&owner, &reference, 12)
                .is_err());
        }
        let denied = fixture
            .ledger
            .resolve_channel_workspace_grant(
                &fixture.owner,
                &reference,
                &fixture.endpoint,
                1,
                &fixture.registry,
                WorkspaceOperationClass::CandidateOnly,
                12,
            )
            .unwrap_err();
        assert_eq!(denied.to_string(), "CHANNEL_WORKSPACE_GRANT_STALE");
        assert!(fixture.resolve(&reference, EXPIRES_AT - 1).is_ok());
        assert_eq!(
            fixture
                .resolve(&reference, EXPIRES_AT)
                .unwrap_err()
                .to_string(),
            "CHANNEL_WORKSPACE_GRANT_EXPIRED_OR_CLOCK_CHANGED"
        );
    }

    #[test]
    fn revoke_is_idempotent_and_an_old_confirmation_cannot_restore_access() {
        let fixture = Fixture::new();
        let draft = fixture.preview();
        let reference = fixture.issue(&draft);
        let revoked = fixture
            .ledger
            .revoke_channel_workspace_grant(&fixture.owner, &reference, 13)
            .unwrap();
        assert_eq!(revoked.revision, 2);
        assert_eq!(
            fixture
                .ledger
                .revoke_channel_workspace_grant(&fixture.owner, &reference, 14)
                .unwrap(),
            revoked
        );
        assert_eq!(
            fixture.resolve(&reference, 14).unwrap_err().to_string(),
            "CHANNEL_WORKSPACE_GRANT_STALE"
        );
        assert!(fixture.resolve(&revoked, 14).is_err());
        assert_eq!(
            fixture
                .ledger
                .issue_confirmed_channel_workspace_grant(
                    &fixture.owner,
                    &fixture.registry,
                    &draft,
                    14
                )
                .unwrap_err()
                .to_string(),
            "CHANNEL_WORKSPACE_GRANT_STALE"
        );
        assert_ne!(fixture.issue(&fixture.preview()), reference);
    }

    #[test]
    fn endpoint_revision_and_instance_generation_changes_invalidate_existing_grants() {
        let mut fixture = Fixture::new();
        let first = fixture.issue(&fixture.preview());
        let prior_endpoint = fixture.endpoint.clone();
        fixture.endpoint.revision += 1;
        let proof = channel_bindings::TrustedChannelSessionOwnership::from_verified_host_operation(
            &fixture.instance,
            &fixture.principal,
            &fixture.endpoint,
            "host-operation:grant-endpoint-change",
        )
        .unwrap();
        fixture
            .ledger
            .put_channel_endpoint_binding(&fixture.endpoint, Some(prior_endpoint.revision), &proof)
            .unwrap();
        assert_eq!(
            fixture.resolve(&first, 12).unwrap_err().to_string(),
            "CHANNEL_WORKSPACE_GRANT_STALE"
        );
        let denied = fixture
            .ledger
            .resolve_channel_workspace_grant(
                &fixture.owner,
                &first,
                &prior_endpoint,
                1,
                &fixture.registry,
                WorkspaceOperationClass::ReadOnly,
                12,
            )
            .unwrap_err();
        assert_eq!(denied.to_string(), "CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED");

        let second = fixture.issue(&fixture.preview());
        let replacement = ChannelInstance {
            generation: 2,
            ..fixture.instance.clone()
        };
        fixture
            .ledger
            .update_channel_instance(fixture.instance.generation, &replacement)
            .unwrap();
        assert_eq!(
            fixture.resolve(&second, 12).unwrap_err().to_string(),
            "CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED"
        );
        fixture.instance = replacement;
        assert_eq!(
            fixture.resolve(&second, 12).unwrap_err().to_string(),
            "CHANNEL_WORKSPACE_GRANT_STALE"
        );
    }

    #[test]
    fn registered_path_changes_and_same_path_directory_replacements_are_rejected() {
        let mut fixture = Fixture::new();
        let workspace = PathBuf::from(&fixture.registry.workspaces[0].path);
        let draft = fixture.preview();
        let reference = fixture.issue(&draft);
        let substitute = fixture.dir.join("substitute");
        fs::create_dir(&substitute).unwrap();
        fixture.registry.workspaces[0].path = substitute.to_str().unwrap().to_owned();
        assert_eq!(
            fixture.resolve(&reference, 12).unwrap_err().to_string(),
            "CHANNEL_WORKSPACE_GRANT_REGISTRATION_CHANGED"
        );
        fixture.registry.workspaces[0].path = workspace.to_str().unwrap().to_owned();
        assert!(fixture.resolve(&reference, 12).is_ok());

        fs::rename(&workspace, fixture.dir.join("original")).unwrap();
        fs::rename(&substitute, &workspace).unwrap();
        assert_eq!(
            fixture.resolve(&reference, 12).unwrap_err().to_string(),
            "CHANNEL_WORKSPACE_GRANT_REGISTRATION_CHANGED"
        );
        assert_eq!(
            fixture
                .ledger
                .issue_confirmed_channel_workspace_grant(
                    &fixture.owner,
                    &fixture.registry,
                    &draft,
                    12
                )
                .unwrap_err()
                .to_string(),
            "CHANNEL_WORKSPACE_GRANT_REGISTRATION_CHANGED"
        );
    }
}

pub(crate) struct PersonalWorkspaceGrantSummary {
    pub(crate) reference: WorkspaceGrantRef,
    pub(crate) operation: WorkspaceOperationClass,
    pub(crate) project_id: String,
    pub(crate) workspace_id: String,
    pub(crate) expires_at: i64,
}

impl LocalRunLedger {
    /// Only live grants for the exact route can be shown as usable settings.
    pub(crate) fn list_channel_workspace_grants(
        &self,
        owner: &LocalChannelIdentity,
        endpoint: &EndpointBinding,
        generation: u64,
        registry: &Registry,
        now: i64,
    ) -> StoreResult<Vec<PersonalWorkspaceGrantSummary>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        let mut stmt = tx.prepare(
            "SELECT grant_id,scope_json
             FROM channel_personal_workspace_grants
             WHERE instance_id=?1 AND installation_id=?2 AND local_principal_id=?3
               AND revision=1 AND revoked_at IS NULL
               AND json_extract(scope_json,'$.expires_at')>?4
               AND json_extract(scope_json,'$.instance_generation')=?5
             ORDER BY json_extract(scope_json,'$.issued_at') DESC, grant_id",
        )?;
        let entries = stmt.query_map(
            params![
                endpoint.instance_id,
                owner.installation_id,
                owner.local_principal_id,
                now,
                generation
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut grants = Vec::new();
        for entry in entries {
            let (grant_id, source) = entry?;
            let scope: FrozenWorkspaceScope = serde_json::from_str(&source)?;
            if scope.endpoint != *endpoint || scope.instance_generation != generation {
                continue;
            }
            if check_scope(&scope, registry, now).is_err()
                || check_route(self, &tx, owner, &scope, now).is_err()
            {
                continue;
            }
            grants.push(PersonalWorkspaceGrantSummary {
                reference: WorkspaceGrantRef {
                    grant_id,
                    revision: 1,
                },
                operation: scope.operation,
                project_id: scope.project_id,
                workspace_id: scope.workspace_id,
                expires_at: scope.expires_at,
            });
        }
        drop(stmt);
        tx.commit()?;
        Ok(grants)
    }

    /// The desktop button belongs to one instance. The stored creation scope
    /// never changes, so checking it first cannot transfer the grant to another instance.
    pub(crate) fn revoke_channel_workspace_grant_for_instance(
        &self,
        owner: &LocalChannelIdentity,
        reference: &WorkspaceGrantRef,
        instance_id: &str,
        generation: u64,
        now: i64,
    ) -> StoreResult<WorkspaceGrantRef> {
        let connection = self.connection()?;
        let row = read_owned(&connection, owner, reference)?
            .ok_or("CHANNEL_WORKSPACE_GRANT_UNAVAILABLE")?;
        if row.scope.endpoint.instance_id != instance_id
            || row.scope.instance_generation != generation
        {
            return Err("CHANNEL_WORKSPACE_GRANT_UNAVAILABLE".into());
        }
        drop(connection);
        self.revoke_channel_workspace_grant(owner, reference, now)
    }
}
