//! The kernel's domain-OS mounter (ME-1b; ADR-029).
//!
//! This is the half of the kernel↔domain-OS boundary that lives in the kernel:
//! it takes a CATALOGUE of [`Installed`] descriptors — names and builders, not
//! constructed modules — decides which of them should run, builds those, gives
//! each a directory and a [`KernelCtx`], and nests its routes under a namespace
//! derived from its identity. The mounting LOGIC has no module-specific branch — that is the ME-1
//! acceptance — and the tests below mount fake modules, so the property cannot
//! quietly become "the mounter happens to work for this one module". As of
//! ME-1b-b this file names no module at all — a compiled-in OS would be named
//! by `serve`'s catalogue, but as of T11 that catalogue is empty: Sin90 (the
//! only module that ever exercised the in-process path) now ships from
//! `iDoris-ai/Sin90` and mounts exclusively through `with_discovered`, like any
//! other out-of-process package. (Fake modules give regression evidence, not
//! proof that no special case exists.)
//!
//! Five rules the CONTRACT cannot enforce on its own, which therefore live here:
//!
//! 1. **Duplicate names are refused.** `DomainOsManifest::validate` checks ONE
//!    manifest for self-consistency; it cannot see the others. Two modules named
//!    `sin90` would collide on the directory, the route namespace AND the event
//!    module at once, so the name is reserved BEFORE the store is opened or any
//!    route is mounted — a later failure must not leave a half-mounted twin.
//! 2. **A module runs the way its entry says, and only that way.** A compiled-in
//!    entry ([`Build::InProcess`]) whose manifest declares an out-of-process
//!    provider is refused — once constructed; a package on disk
//!    ([`Build::Package`]) must declare one, and is started as its own process
//!    under a supervisor with the kernel's proxy in front (SUP-4). A DISABLED
//!    entry is never constructed or started; see the ordering note below.
//! 3. **A failed `open_store` degrades that module ONLY.** The kernel nests its
//!    OWN 503 router under the namespace rather than the module's — a module
//!    whose store is gone is exactly the one least able to answer correctly, and
//!    `open_store` returning `Err` cannot stop it from handing back handlers that
//!    answer 200.
//! 4. **Modules mount BEFORE kernel auth.** An axum layer applies only to routes
//!    already on the router, so nesting after `.layer(auth)` would leave every
//!    module route unauthenticated. [`mount_all`] returns a router for the CALLER
//!    to fold in before its auth layer, and
//!    [`crate::server::build_router_with_modules`] does exactly that;
//!    `module_routes_are_behind_kernel_auth` in `server.rs` is the regression,
//!    verified by mutation (swap the two lines and it goes 401 → 200).
//! 5. **A name that is already a kernel route segment is refused.** axum PANICS on
//!    an exact route overlap, so a module called `health` would kill the daemon at
//!    startup rather than lose a routing contest — see [`agent24_attach::attached::RESERVED_KERNEL_SEGMENTS`].
//!
//! The pass runs `identity → admission → registry policy → construction → mount`,
//! and the position of CONSTRUCTION is load-bearing: a module the user switched off
//! is never built, which is what lets them switch off one whose constructor is
//! breaking the daemon. The cost is that manifest-derived admission (the
//! out-of-process transport) cannot run for a module that was never constructed —
//! such an entry reports `Disabled`, which is true, and is refused the moment it is
//! enabled.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use agent24_components::identity::{IdentityDirectory, Origin, OriginKind};
use agent24_domain::{Capability, DomainModule, EventBroadcast, EventSink, Grants, KernelCtx};
use agent24_protocol::EventBody;

use crate::capabilities::requires::{self, Consent, GrantForm, RequiresSpec};
use axum::Router;

/// The daemon-level dependencies the OOP callback handlers need, threaded
/// through [`mount_all`] **by value** and lent to each [`mount_package`] as
/// `&CallbackDeps` (design §10.3, v3 M-B). Whatever a handler keeps for its
/// own generation-spanning lifetime is `.clone()`d (an `Arc`) out of this
/// struct inside `mount_package`'s `MethodsFor` closure — the struct itself
/// is dropped the moment `mount_all` returns, which is deliberate: ME4-S2's
/// model usage channel (`ModelCallbackDeps.usage`, the `models` field below)
/// relies on exactly that drop to close down cleanly (design §6.3) — its
/// sender otherwise only lives on in each mounted module's `ModelGrant`.
/// S1 landed this with `scheduler` only; `models` is ME4-4.2.2b2, added to
/// this SAME struct rather than as a second parameter to `mount_all`.
///
/// Deliberately NOT `Clone` (review round 2, L3): S2 relies on `mount_all`'s
/// own return being the only place this struct is ever dropped, to close
/// down its usage channel. A `Clone` impl would let a caller keep a second
/// copy alive past that point, silently defeating it — there is no
/// legitimate reason to copy this struct rather than pass the one value
/// through by reference, which `mount_package` already does.
pub struct CallbackDeps {
    pub scheduler: Arc<agent24_scheduler::Scheduler>,
    /// `None` when this daemon has no model deps to hand out (there is no
    /// such daemon in production — `serve()` always builds one — but tests
    /// that don't care about model routing pass `None` rather than wiring a
    /// router; design §2.4/§10.3). A module requesting `models` while this
    /// is `None` gets no grant, same outcome as not holding the capability
    /// (invariant #134).
    pub models: Option<crate::model_callback::ModelCallbackDeps>,
    pub assistant: Option<crate::assistant_callback::AssistantCallbackDeps>,
    /// Audit store for `_a24/net/fetch`. `None` grants no `net`.
    pub net_audit: Option<agent24_store::Store>,
}

// Single definition lives in `attached` so attach validation and mount
// admission share one list. The mount pass only needs the predicate; the
// route-equality test imports the slice from `agent24_attach::attached` itself.
pub(crate) use agent24_attach::attached::is_reserved_kernel_segment;

/// Adapts the daemon's WS hub to the contract's transport. Only the kernel builds
/// one of these, which is what makes a module's sink reach real subscribers —
/// see the trust model in `agent24_domain`.
pub(crate) struct HubBroadcast(pub(crate) crate::events::EventsHub);

impl EventBroadcast for HubBroadcast {
    fn send(&self, body: EventBody) {
        self.0.broadcast(body);
    }
}

/// Adapts [`crate::module_approval_broker::ModuleApprovalBroker`] to the
/// contract's `ApprovalBackend` trait (T7b/ME-3e design doc, decision 6) —
/// the daemon-side counterpart of [`HubBroadcast`] above. Only the kernel
/// builds one of these, for a module it granted [`Capability::Approval`].
struct PolicyApprovalBackend(Arc<crate::module_approval_broker::ModuleApprovalBroker>);

impl agent24_domain::ApprovalBackend for PolicyApprovalBackend {
    fn submit<'a>(
        &'a self,
        module: &'a str,
        kind: agent24_protocol::ModuleApprovalKind,
        action: String,
        target: Option<String>,
        payload: serde_json::Value,
    ) -> agent24_domain::ApprovalFuture<
        'a,
        std::result::Result<
            agent24_protocol::ApprovalAnswer,
            agent24_protocol::ApprovalRequestError,
        >,
    > {
        Box::pin(async move {
            // `gate` runs through the SAME validation the wire handler uses
            // (`crate::approval_callback`, T7c/ME-3e design doc "闭集匹配") —
            // one free function, so the two paths cannot disagree about what
            // is in the closed set OR about how `target` gets canonicalized
            // (judgement 16). On success, `target` is REPLACED with the
            // canonicalized form — never the raw string the module passed —
            // exactly like the wire path does.
            let (action, target) = if kind == agent24_protocol::ModuleApprovalKind::Gate {
                let canonical = crate::module_approval_broker::validate_gate_action(
                    &action,
                    target.as_deref(),
                )?;
                (canonical.action, Some(canonical.target))
            } else {
                (action, target)
            };
            // No token to admit here (T7b design doc decision 6): an
            // in-process module IS the daemon, so there is no callback
            // channel/`Generation` to check against — `submit` composes the
            // idempotency lookup and the insert directly.
            self.0
                .submit(module, &mint_request_id(), kind, action, target, payload)
                .await
        })
    }

    fn status<'a>(
        &'a self,
        module: &'a str,
        approval_id: &'a str,
    ) -> agent24_domain::ApprovalFuture<
        'a,
        std::result::Result<
            agent24_protocol::ApprovalAnswer,
            agent24_protocol::ApprovalRequestError,
        >,
    > {
        Box::pin(self.0.status(module, approval_id))
    }
}

/// A fresh `request_id` for an in-process submission (T7b/ME-3e). Unlike the
/// out-of-process wire path, an in-process module has no proxied HTTP
/// request to correlate with — a Rust function call cannot lose its response
/// in transit the way a JSON-RPC round trip over a socket can, so there is no
/// retry scenario for `(module, request_id, kind)` idempotency to protect
/// against here. A fresh id per call is therefore correct: it simply means
/// the idempotency lookup this crate's `submit` performs will never find a
/// match for an in-process caller, which is the right behavior (every
/// in-process `submit` call is a distinct request).
fn mint_request_id() -> String {
    agent24_core::util::ulid()
}

/// What the kernel needs in order to lend a module a memory partition: the
/// authenticated user, and the base to lend from.
///
/// Bundled so `mount_all` cannot be handed one without the other, and so the
/// whole capability is `Option` at the call site — a daemon whose memory base
/// failed to open lends nothing rather than half a handle.
pub struct MemoryLease {
    pub user: String,
    /// The org the user is acting in, resolved ONCE at startup.
    ///
    /// Resolved rather than derived, and held rather than re-read: it is an
    /// input to every partition key, so a lease whose org could change between
    /// two mounts would hand two modules keys from different orgs in one run.
    pub org: crate::os_memory::OrgId,
    pub kv: agent24_memory::KvStore,
    authorizer: Arc<dyn crate::authz::Authorizer>,
}

impl MemoryLease {
    /// Resolve the org for `user`, then bring any partition still on F1's key
    /// format onto its (org, space) identity.
    ///
    /// Returns `None` if the org cannot be resolved — a daemon that cannot say
    /// which org it is acting in lends no memory at all, rather than lending
    /// partitions under a guessed one. The re-key sweep is best-effort by
    /// contrast: it reports per-partition failures and leaves those rows on v1,
    /// which the catalog's UNIQUE `(org_id, space_id)` then turns into a refused
    /// capability for that module rather than a silently fresh partition.
    pub async fn open(user: &str, kv: agent24_memory::KvStore) -> Option<Self> {
        let org = match kv.ensure_org_for_user(user).await {
            Ok(id) => crate::os_memory::OrgId::from_store(id),
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "could not resolve the org for the authenticated user; withholding \
                     the memory capability from every module rather than keying \
                     partitions under a guessed org"
                );
                return None;
            }
        };
        match crate::os_memory::OsMemoryCatalog::migrate_legacy_partitions(&kv).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("re-keyed {n} memory partition(s) from v1 onto (org, space)"),
            Err(e) => tracing::error!(error = %e, "the v1 partition sweep could not run"),
        }
        Some(Self {
            user: user.to_owned(),
            org,
            kv,
            authorizer: Arc::new(crate::authz::ModulePrivateOnly),
        })
    }
    /// T8.5c-W-mount decision 4: the daemon-level OOP connection-admission
    /// permit, or `None` if this lease's store has no headroom to offer one
    /// (the ephemeral `:memory:` pool — its one connection is already needed
    /// in-process, so `max_connections - 1 = 0` leaves nothing to lend; see
    /// `agent24_memory::KvStore::oop_admission`'s doc). Reads `self.kv`
    /// fresh every call rather than caching: there is then no second copy of
    /// this value that could ever disagree with what `self.kv` actually is.
    pub fn admission(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        self.kv.oop_admission()
    }

    /// Ensure `manifest`'s partition is durably recorded — or NOTHING, if it
    /// could not be. Does not by itself confirm this run mounted it; the
    /// caller must call [`crate::os_memory::OsMemoryCatalog::mark_mounted`]
    /// once it has confirmed the mount actually succeeded (T8.5c-W-mount
    /// decision 5).
    ///
    /// The catalog write is a precondition, not bookkeeping done afterwards. A
    /// partition the kernel lends but never records is orphaned data: rows under
    /// a NUL-containing owner key that no later export, erase or key-version
    /// migration can attribute to a user or a module. Refusing the capability
    /// costs the module its memory for this run; lending it anyway costs the
    /// user their ability to find the data again.
    async fn lend(
        &self,
        manifest: &agent24_domain::DomainOsManifest,
        catalogue: &crate::os_memory::OsMemoryCatalog,
    ) -> Option<(
        Arc<crate::os_memory::OsScopedMemory>,
        crate::os_memory::OsMemoryPartition,
    )> {
        let space = crate::os_memory::SpaceId::module_private(manifest.name());
        let decision = self.authorizer.decide(&crate::authz::AccessRequest {
            actor: crate::authz::Actor::User(&self.user),
            module: manifest.name(),
            space: &space,
            // Lending gives a read/write handle, so request write access.
            op: crate::authz::Op::Write,
            scope: None,
        });
        if !decision.allow {
            tracing::warn!(
                module = manifest.name(),
                reason = decision.reason,
                "withholding the module's memory capability"
            );
            return None;
        }
        match catalogue
            .ensure_recorded(&self.org, &self.user, manifest, &self.kv)
            .await
        {
            Ok(partition) => Some((
                Arc::new(crate::os_memory::OsScopedMemory::new(&partition, &self.kv)),
                partition,
            )),
            Err(e) => {
                tracing::error!(
                    module = manifest.name(),
                    error = %e,
                    "could not record the module's memory partition; withholding the \
                     memory capability rather than creating rows nothing can attribute"
                );
                None
            }
        }
    }
}

/// What happened to one module, for logging and for `agent24 os` later. Kept
/// separate from the router because a mount that FAILED is still a fact the
/// operator needs, not something to swallow into a 503 nobody reads — and a
/// REFUSED module has no route at all, so a 503 could not carry it either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountReport {
    pub name: String,
    pub namespace: String,
    /// The module's version, always the CATALOGUE's copy — which exists before any
    /// module does. A constructed module whose manifest states a different version
    /// is refused rather than mounted, so for anything that IS mounted the two
    /// agree and this is not a second answer.
    ///
    /// Held here rather than in a name-keyed side table: two modules claiming one
    /// name would otherwise have the loser reported with the winner's version, and
    /// ME-3 makes that collision real.
    pub version: String,
    /// What the registry said about this module WHEN THE DAEMON STARTED.
    ///
    /// `agent24 os` needs "has the config changed since we mounted?", and that is
    /// not the same question as "is it running?". Comparing config-now against
    /// RUNNING conflates a pending toggle with a module that is enabled and simply
    /// unhealthy — the first is fixed by a restart, the second is not.
    ///
    /// `None` means the registry gave no usable answer at startup: unparseable, OR
    /// parseable but semantically rejected (an unknown-disabled entry). There is
    /// nothing to compare against, so the view reports a pending change only once
    /// the registry is USABLE again — a file that is still broken cannot be applied
    /// by restarting, and saying otherwise sent the user to restart into the same
    /// degradation.
    pub enabled_at_start: Option<bool>,
    pub outcome: MountOutcome,
    /// Capabilities a LIVE module holds: the intersection of what its manifest
    /// asked for and the form's ceiling (`capabilities::requires::KERNEL_GRANTS`
    /// in process, `KERNEL_OOP_GRANTS` out of process).
    ///
    /// Empty for every outcome other than [`MountOutcome::Mounted`], because no
    /// `KernelCtx` was handed over — for a disabled entry the manifest was never
    /// even read, and for one that failed to open its store the grants were
    /// computed but never given. Empty therefore means "holds nothing", which is
    /// true in every one of those cases.
    pub granted: Vec<String>,
    /// Whether the module's declared `requires_models` are actually there
    /// (ME-2's "缺资源明确报错").
    pub resources: ResourceStatus,
    /// D9 list from the manifest, when this pass has read one (ADR-038 C7).
    /// `None` for an in-process module that was refused or disabled before
    /// construction: its manifest does not exist until it is built.
    pub d9: Option<crate::component_manifest::OsD9>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountOutcome {
    /// Routes are live.
    Mounted,
    /// The user switched it off in `os.json`. Its namespace answers 503, NOT 404:
    /// "this is off" and "this does not exist" send an operator to different
    /// places, and only one of them is true.
    Disabled,
    /// Namespace serves 503, from the KERNEL rather than the module: its directory
    /// could not be prepared, its store failed to open, or the registry itself was
    /// unreadable so we refused to guess whether the user wanted it. The wire
    /// distinguishes the last case (`registry_invalid`) from the first two
    /// (`module_unavailable`), because they send an operator to different files.
    Degraded(String),
    /// Not mounted at all — NO routes, not even 503 ones: a duplicate name, a
    /// kernel-reserved name, or a manifest that disagrees with how its entry is
    /// provided (a compiled-in module declaring an out-of-process provider, a
    /// package on disk declaring an in-process crate).
    Refused(String),
    /// Refused for a reason `/components` reports by name (`failed` plus the
    /// reason's code), not just `refused`. Like [`Self::Refused`]: no routes.
    RefusedFor(RefusalReason, String),
}

/// Why a package was refused at admission, for the reasons that have a code of
/// their own in `/api/v1/components`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// `provides` names an id REGISTRY.md reserves (see
    /// [`crate::component_manifest::capability_id_reserved`]).
    ReservedCapabilityId,
    /// A user-installed package named like a builtin component, and not the
    /// bundled Documents package.
    ReservedComponentName,
    /// Another module, earlier in the catalogue, already declared the same id.
    DuplicateCapabilityId,
    /// Scan or pre-spawn recheck refused the package. The code is
    /// [`agent24_components::integrity::IntegrityReason::code`], copied from
    /// the typed error, never parsed out of the message.
    PackageIntegrity(agent24_components::integrity::IntegrityReason),
}

impl RefusalReason {
    /// The `reason` string `/components` shows.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ReservedCapabilityId => "reserved_capability_id",
            Self::ReservedComponentName => "reserved_component_name",
            Self::DuplicateCapabilityId => "duplicate_capability_id",
            Self::PackageIntegrity(reason) => reason.code(),
        }
    }
}

/// Drop packages whose tree no longer matches the digest discovery froze.
///
/// Scan and the first spawn are not the same moment. A package that fails
/// here is not registered and not mounted. A cancelled recheck drops the
/// package without an integrity reason: shutdown is not a refusal.
/// Returns the integrity refusals, in catalogue order.
pub fn retain_rechecked(
    catalogue: &mut Vec<Installed>,
    cancel: &tokio_util::sync::CancellationToken,
    policy: &agent24_os_packages::signature::Policy,
) -> Vec<agent24_os_packages::discovery::Refused> {
    let mut dropped = Vec::new();
    catalogue.retain(|entry| {
        let Build::Package(package) = &entry.build else {
            return true;
        };
        match agent24_os_packages::discovery::recheck_with_policy(
            &package.dir,
            &package.digest,
            cancel,
            policy,
        ) {
            Ok(()) => {
                // Resolve and check signatures on the discovery blocking worker.
                // A failed identity check leaves an ordinary, gated package.
                let _ = package.first_party_identity();
                true
            }
            Err(agent24_os_packages::discovery::RecheckError::Cancelled) => false,
            Err(agent24_os_packages::discovery::RecheckError::Failed { integrity, message }) => {
                dropped.push(agent24_os_packages::discovery::Refused {
                    dir: package.dir.clone(),
                    why: message,
                    integrity,
                    declared: Some((entry.name.clone(), entry.version.clone())),
                });
                false
            }
        }
    });
    dropped
}

fn directory_identity(file_name: &str, taken: &std::collections::BTreeSet<String>) -> String {
    let mut base: String = file_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if base.is_empty() {
        base = "pkg".to_owned();
    }
    // `dir-` plus a numeric suffix must stay inside the module-name limit.
    base.truncate(48);
    let mut n = 1u32;
    loop {
        let candidate = if n == 1 {
            format!("dir-{base}")
        } else {
            format!("dir-{base}-{n}")
        };
        if agent24_domain::is_valid_module_name(&candidate) && !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
        if n > 10_000 {
            return format!("dir-pkg-{n}");
        }
    }
}

/// One integrity refusal's component id. The declared name is kept only when
/// the manifest parsed and the name is not already a component. Otherwise
/// the host invents a directory identity, so a forged `name:` cannot cover
/// a real component.
struct RefusalIdentity {
    name: String,
    version: String,
    reason: agent24_components::integrity::IntegrityReason,
    why: String,
}

fn refusal_identities(
    refusals: &[agent24_os_packages::discovery::Refused],
    existing_names: &BTreeSet<String>,
) -> Vec<RefusalIdentity> {
    let mut taken = existing_names.clone();
    // An id reserved for a package is not pre-claimed here. The desktop installs
    // that package under its name; pre-claiming it renamed the package's own
    // integrity refusal to `dir-*`, so the official row stayed `absent`. Every
    // other reserved id is taken, so a forged `name:` cannot cover it.
    let identity = crate::component_manifest::embedded_identity();
    for entry in identity.all_reserved() {
        if entry.origin.kind() != OriginKind::Package {
            taken.insert(entry.id.clone());
        }
    }
    let mut out = Vec::new();
    for refused in refusals {
        let Some(reason) = refused.integrity else {
            continue;
        };
        let (name, version) = match &refused.declared {
            Some((name, version)) if declared_name_kept(identity, name, &refused.dir, &taken) => {
                (name.clone(), version.clone())
            }
            _ => {
                let file_name = refused
                    .dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("package");
                (directory_identity(file_name, &taken), String::new())
            }
        };
        taken.insert(name.clone());
        out.push(RefusalIdentity {
            name,
            version,
            reason,
            why: refused.why.clone(),
        });
    }
    out
}

/// Names [`OsConfig::unknown_disabled`](crate::os_config::OsConfig::unknown_disabled)
/// may see. Catalogue names, plus each integrity refusal's component id
/// (the declared name, or `dir-*` when that name is not kept). Disabling a
/// refused package is a real configuration: the package is on disk and
/// `/os` can write the entry. Leaving the name out of this set makes that
/// entry look like a typo and degrades every module.
pub(crate) fn registry_provided_names(
    catalogue: &[Installed],
    integrity_refusals: &[agent24_os_packages::discovery::Refused],
) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = catalogue.iter().map(|entry| entry.name.clone()).collect();
    for identity in refusal_identities(integrity_refusals, &names) {
        names.insert(identity.name);
    }
    names
}

/// Component rows for integrity refusals. `provides` stays empty: a damaged
/// manifest's capability list is not usable. The name is the same one
/// [`registry_provided_names`] counts, so a disable of the row `/os` shows
/// is not `unknown_disabled`.
pub fn integrity_refusal_reports(
    refusals: &[agent24_os_packages::discovery::Refused],
    existing: &[MountReport],
) -> Vec<MountReport> {
    let existing_names = existing.iter().map(|report| report.name.clone()).collect();
    refusal_identities(refusals, &existing_names)
        .into_iter()
        .map(|identity| MountReport {
            name: identity.name.clone(),
            namespace: agent24_domain::DomainOsManifest::declared_namespace(&identity.name),
            version: identity.version,
            enabled_at_start: None,
            outcome: MountOutcome::RefusedFor(
                RefusalReason::PackageIntegrity(identity.reason),
                identity.why,
            ),
            granted: Vec::new(),
            resources: ResourceStatus::NotChecked,
            d9: None,
        })
        .collect()
}

/// Whether a parsed manifest name may be the component id.
///
/// A forged reserved name is rejected. An id reserved for a package is allowed
/// only when the package directory is the one the identity directory expects —
/// the copy the app installs. A manifest in some other directory that carries
/// that name is still a forgery and keeps a `dir-*` identity.
fn declared_name_kept(
    identity: &IdentityDirectory,
    name: &str,
    dir: &std::path::Path,
    taken: &std::collections::BTreeSet<String>,
) -> bool {
    agent24_domain::is_valid_module_name(name)
        && !taken.contains(name)
        && identity
            .origin_conflict(name, &package_origin(dir))
            .is_none()
}

/// The identity-directory origin of a package found in `dir`.
fn package_origin(dir: &std::path::Path) -> Origin {
    Origin::Package {
        dir_name: dir
            .file_name()
            .and_then(|file| file.to_str())
            .unwrap_or_default()
            .to_owned(),
    }
}

/// Take every attached registration's name in `identity`, before the package
/// pass. An attached module registered first keeps its name: a same-named
/// package is then refused. A record under a reserved id (stored before the
/// rule) claims nothing.
///
/// A read failure is logged and treated as empty: a missing file is the true
/// empty registry, and a broken file must not be invented into a refusal list.
fn replay_attached_claims(identity: &IdentityDirectory) {
    let Some(path) = agent24_attach::attached::config_path() else {
        return;
    };
    let views = match agent24_attach::attached::list(&path) {
        Ok(views) => views,
        Err(err) => {
            tracing::error!(
                "could not read {path:?} to check for attached-module name clashes ({err}); \
                 proceeding as if none are registered — a package that happens to share a \
                 live attach registration's name will NOT be refused this boot"
            );
            return;
        }
    };
    for view in views {
        let origin = Origin::Attach {
            manifest_digest: view.manifest_digest,
        };
        if let Err(conflict) = identity.claim(&view.name, origin, &[]) {
            tracing::warn!(name = %view.name, ?conflict, "attached record does not claim its name");
        }
    }
}

/// A module's `provides` against REGISTRY.md and the ids earlier modules took.
fn capability_refusal(
    identity: &IdentityDirectory,
    d9: &crate::component_manifest::OsD9,
    reports: &[MountReport],
) -> Option<(RefusalReason, String)> {
    if let Some(id) = d9.reserved_capability(identity) {
        return Some((
            RefusalReason::ReservedCapabilityId,
            format!(
                "capability id {id:?} is reserved (REGISTRY.md provider, builtin component or \
                 mcp-*); module {:?} may not declare it",
                d9.name
            ),
        ));
    }
    // An id is held by an earlier module that was NOT refused, whatever else
    // happened to it (mounted, disabled, degraded). A module refused later for
    // another reason (a manifest that disagrees with its entry, say) holds
    // nothing, so it cannot make a valid later package look like a duplicate.
    d9.provides.iter().find_map(|p| {
        reports
            .iter()
            .filter(|r| {
                !matches!(
                    r.outcome,
                    MountOutcome::Refused(_) | MountOutcome::RefusedFor(..)
                )
            })
            .find(|r| {
                r.name != d9.name
                    && r.d9
                        .as_ref()
                        .is_some_and(|other| other.provides.iter().any(|q| q.id == p.id))
            })
            .map(|owner| {
                (
                    RefusalReason::DuplicateCapabilityId,
                    format!(
                        "capability id {:?} is already declared by {:?}",
                        p.id, owner.name
                    ),
                )
            })
    })
}

/// Whether a module's declared resources are present.
///
/// Deliberately NOT a mount outcome. A module whose model is missing still
/// mounts: most of its surface works, the model matters only when a request
/// actually needs it, and refusing to mount would turn a partial limitation into
/// a total outage. The point is that the user can SEE it — in the startup log and
/// in `agent24 os` — instead of discovering it as a confusing failure later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceStatus {
    /// The module never got far enough to be worth checking — refused, disabled,
    /// or blocked by an unreadable registry. Distinct from [`Self::Satisfied`]
    /// because "we did not look" and "we looked and it was fine" are different
    /// claims, and only one of them should appear in `agent24 os`.
    NotChecked,
    /// Nothing declared, or everything declared is present.
    Satisfied,
    /// These declared models were not found.
    MissingModels(Vec<String>),
    /// The check could not run — typically no provider answered. **Not** the same
    /// as "missing": reporting an unreachable provider as a missing model would
    /// send the user hunting for a model they already have.
    Unknown(String),
}

/// A startup snapshot of model ids. Late adopt reads this instead of probing
/// providers again. `Err` is [`ResourceStatus::Unknown`], never "missing".
#[derive(Clone)]
pub struct FixedInventory(pub std::result::Result<Vec<String>, String>);

impl Default for FixedInventory {
    fn default() -> Self {
        Self(Err("model inventory was not probed".to_owned()))
    }
}

impl ModelInventory for FixedInventory {
    fn available(&self) -> std::result::Result<&[String], String> {
        match &self.0 {
            Ok(ids) => Ok(ids),
            Err(why) => Err(why.clone()),
        }
    }
}

/// Callback directory, trampoline, and timings for a package adopted after
/// startup. The activation, supervisor list, and shutdown token stay on
/// `AppState`: a [`crate::component_activation::StartPlan`] must not own the
/// process host or the board that holds its `Current`.
#[derive(Clone)]
pub struct OsSpawn {
    pub callback_dir: Arc<agent24_os_proto::endpoint::CallbackDir>,
    pub trampoline: agent24_os_proto::launch::Trampoline,
    pub timings: agent24_os_proto::supervisor::Timings,
}

/// Answers "is this model available?" for the mount-time resource check.
///
/// A trait rather than a direct `ModelRouter` call so the mounter stays testable
/// without a router, and — more importantly — so the ENUMERATION happens once,
/// outside the per-module loop. `ModelRouter::models` queries every provider over
/// the network; doing that per module would multiply startup latency by the
/// module count and make a slow provider look like a module problem.
pub trait ModelInventory: Send + Sync {
    /// Every model id currently on offer, or why that could not be determined.
    fn available(&self) -> std::result::Result<&[String], String>;
}

fn check_resources(inv: &dyn ModelInventory, required: &[String]) -> ResourceStatus {
    if required.is_empty() {
        return ResourceStatus::Satisfied;
    }
    match inv.available() {
        Err(why) => ResourceStatus::Unknown(why),
        Ok(have) => {
            let missing: Vec<String> = required
                .iter()
                .filter(|r| !have.iter().any(|h| h == *r))
                .cloned()
                .collect();
            if missing.is_empty() {
                ResourceStatus::Satisfied
            } else {
                ResourceStatus::MissingModels(missing)
            }
        }
    }
}

/// Create a module's directory, DECLINING an existing symlink at that path.
///
/// Declining means the module degrades to a 503 namespace
/// ([`MountOutcome::Degraded`]), not [`MountOutcome::Refused`] — its storage is
/// unavailable, which is the same class of problem as a store that will not open.
///
/// **This is a check, not a guarantee, and the difference matters.** It catches
/// the case that actually happens — `~/.agent24/os/cos72` symlinked at Sin90's
/// directory, so two domain OSes share one store — instead of silently
/// contaminating them. It does NOT make the path traversal
/// symlink-safe: an ancestor of `root` may be a link, and the check is inherently
/// TOCTOU-prone (the path can change between the `symlink_metadata` and the
/// `create_dir_all`). Real isolation needs `openat`-style directory handles, which
/// is tracked in `improvement/` rather than half-claimed here. The contract's
/// wording was corrected to match what this actually does.
///
/// `spawn_blocking` because this runs on a Tokio worker: startup is not hot, but a
/// module directory on a slow or network filesystem should not stall the runtime.
async fn prepare_dir(dir: &Path) -> std::result::Result<(), String> {
    let dir = dir.to_path_buf();
    #[cfg(test)]
    let prepared = dir.clone();
    tokio::task::spawn_blocking(move || {
        match std::fs::symlink_metadata(&dir) {
            // A symlink at the module's own directory. Windows junctions are
            // name-surrogate reparse points and report as symlinks here, which is
            // the right answer — they redirect traversal exactly like unix links.
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "module directory {} is a symlink; declining it rather than \
                     risk sharing another module's store",
                    dir.display()
                ));
            }
            // A real entry already there, or nothing there yet: `create_dir_all`
            // sorts both out (idempotent for a directory, an error for a file).
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Anything else — PermissionDenied, a broken mount — must NOT fall
            // through: continuing would silently SKIP the symlink check on exactly
            // the path we could not inspect.
            Err(e) => {
                return Err(format!(
                    "cannot inspect module directory {}: {e}",
                    dir.display()
                ));
            }
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))
    })
    .await
    .unwrap_or_else(|e| Err(format!("directory preparation task failed: {e}")))?;
    #[cfg(test)]
    note_prepared_dir(&prepared);
    Ok(())
}

/// A test cancels the shutdown token once `prepare_dir` has succeeded and
/// before `mount_package` goes on to register a supervisor.
#[cfg(test)]
type PrepareHook = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

#[cfg(test)]
static AFTER_PREPARE_DIR: std::sync::Mutex<Option<PrepareHook>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn note_prepared_dir(dir: &Path) {
    let hook = AFTER_PREPARE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(hook) = hook {
        hook(dir);
    }
}

/// A test cancels after the supervisor is registered and before the namespace
/// route is published. `mark_mounted` is the await in that gap; the hook is
/// how a test stands in it without depending on the lend.
#[cfg(test)]
type PublishHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(test)]
static BEFORE_ROUTE_PUBLISH: std::sync::Mutex<Option<PublishHook>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn note_before_route_publish(name: &str) {
    let hook = BEFORE_ROUTE_PUBLISH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(hook) = hook {
        hook(name);
    }
}

/// Nest the KERNEL's 503 under `namespace`, for a module that could not be
/// brought up.
///
/// `nest` covers the namespace root and its descendants but NOT the bare trailing
/// slash — matchit's `{*rest}` does not match an empty segment — so that gets its
/// A store or directory failure specifically — a registry failure uses
/// [`registry_invalid_namespace`], because the two send an operator to different
/// files. Both go through [`nest_503`], which is where the trailing-slash and
/// all-methods rules live so they cannot drift between the callers.
fn degraded_namespace(app: Router, namespace: &str, module: &str) -> Router {
    let m = module.to_owned();
    nest_503(app, namespace, move || {
        agent24_domain::http::module_unavailable(&m)
    })
}

/// The namespace response when the REGISTRY itself could not be read.
///
/// Its own code, not `module_unavailable`: nothing is wrong with the module, and
/// sending an operator to look at it would waste their time. The one thing a
/// client can act on here is that `os.json` is broken, so the wire says exactly
/// that — a message that only reached the log would be invisible to a CLI daemon
/// whose stderr is discarded.
fn registry_invalid_namespace(app: Router, namespace: &str, why: &str) -> Router {
    let why = why.to_owned();
    nest_503(app, namespace, move || {
        agent24_domain::http::error_response(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "registry_invalid",
            &format!("no domain OS is mounted: {why}"),
        )
    })
}

/// Nest a fixed 503 over a whole namespace.
///
/// `nest` covers the namespace root and its descendants but NOT the bare trailing
/// slash — matchit's `{*rest}` does not match an empty segment — so that gets its
/// own route, and `any` rather than `get` because a namespace that is down must
/// answer the same way to every method. One implementation for all three callers
/// (degraded, disabled, registry-invalid) so that rule cannot drift between them.
fn nest_503<F>(app: Router, namespace: &str, body: F) -> Router
where
    F: Fn() -> axum::response::Response + Clone + Send + Sync + 'static,
{
    let handler = move || {
        let body = body.clone();
        async move { body() }
    };
    app.nest(namespace, Router::new().fallback(handler.clone()))
        .route(&format!("{namespace}/"), axum::routing::any(handler))
}

/// Nest the "switched off" 503 under `namespace`.
///
/// A KERNEL response with its own code, not the module's and not
/// [`agent24_domain::http::module_unavailable`]: "you turned this off" and
/// "something broke" need different actions, and collapsing them sends an
/// operator hunting for a fault that does not exist. 503 rather than 404 because
/// the feature exists and the routes are real — it is simply not running.
///
/// It lives here rather than in the shared contract because it is kernel POLICY:
/// no module ever serves it, and it names the kernel's own `os.json`.
fn disabled_namespace(app: Router, namespace: &str, module: &str) -> Router {
    let m = module.to_owned();
    nest_503(app, namespace, move || {
        agent24_domain::http::error_response(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "module_disabled",
            &format!("the {m} module is disabled in os.json"),
        )
    })
}

/// One entry in what this build PROVIDES — named WITHOUT being constructed.
///
/// The identity has to exist before construction, or the kernel cannot answer
/// "what is installed?" for a module it decided not to build. That matters in
/// exactly the case where it matters most: a module whose constructor RETURNS AN
/// ERROR must still have a name for `agent24 os disable` to act on, and a module
/// that is switched off must appear in the list — one that only showed up once it
/// was already on could never be turned on.
///
/// A constructor that PANICS is not contained: it takes the daemon down before any
/// of this runs. Containing that needs a process boundary (ME-3), and claiming
/// otherwise here would be the kind of promise this contract keeps getting wrong.
pub struct Installed {
    pub name: String,
    pub version: String,
    /// How the module comes to exist. Acted on ONLY after IDENTITY admission
    /// (name validity, duplicates, kernel-reserved names) and registry policy
    /// have said it should run — so a switched-off or badly-named entry is never
    /// constructed, and never started.
    pub build: Build,
}

/// Where a module comes from.
pub enum Build {
    /// Compiled in: build it by calling this. Manifest-derived admission
    /// necessarily happens after, because the manifest does not exist until the
    /// module does.
    ///
    /// No production code constructs this variant as of T11 (Sin90, the one
    /// compiled-in module this ever named, now ships out-of-process from
    /// `iDoris-ai/Sin90`) — the tests below still do, to exercise the mounter's
    /// in-process path with fake modules. `#[allow(dead_code)]` rather than
    /// deleting the variant: a future compiled-in OS is still just another
    /// catalogue entry, and this is the arm it would use.
    #[allow(dead_code)]
    #[allow(clippy::type_complexity)]
    InProcess(Box<dyn Fn() -> std::result::Result<Arc<dyn DomainModule>, String> + Send + Sync>),
    /// A package found on disk, run as its own process (ME-3, SUP-4). Its
    /// manifest was read and validated at discovery.
    Package(Box<Package>),
}

/// A discovered package: what a supervisor needs to start it.
pub struct Package {
    pub market: Option<agent24_os_packages::market::VerifiedEntry>,
    pub manifest: agent24_domain::DomainOsManifest,
    /// Where the manifest was read from; the spawn command resolves under it.
    pub dir: std::path::PathBuf,
    /// `sha256:<hex>` of the manifest's bytes — what the module must report in
    /// its handshake.
    pub digest: String,
    /// macOS Developer ID team of the package executable, when it was read.
    /// `None` off macOS, or when the team could not be read. Not a grant.
    pub signing_team: Option<String>,
    /// Canonical package-relative command after the first-party check. Cache
    /// refusal too, so one mount never uses two different trust decisions.
    pub first_party: std::sync::OnceLock<Option<agent24_domain::SpawnCommand>>,
    /// Accepted as a development install (`agent24 os install --dev`); its
    /// signer was not checked, so `signing_team` is always `None`.
    pub dev: bool,
}

/// What the daemon lends every out-of-process module: where their callback
/// sockets live, how to start them, and how long to wait for them.
pub struct ProcessHost {
    pub signature: agent24_os_packages::signature::Policy,
    pub callback_dir: Arc<agent24_os_proto::endpoint::CallbackDir>,
    pub trampoline: agent24_os_proto::launch::Trampoline,
    pub timings: agent24_os_proto::supervisor::Timings,
    /// Every module started, owned from the moment it starts — so a shutdown
    /// that begins while later packages are still being mounted stops the
    /// earlier ones too — and closed by the shutdown, after which nothing
    /// starts (review of SUP-4, rounds 2 and 3).
    pub supervisors: Arc<Supervisors>,
    /// Daemon shutdown. `recheck` hashes on this token so a shutdown stops
    /// the hash and does not spawn the next run.
    pub shutdown: tokio_util::sync::CancellationToken,
    /// When `Some`, out-of-process packages are registered cold at mount and
    /// `supervise`d later through [`crate::component_activation::ComponentActivation::ensure`].
    /// `None` keeps the historical eager start (existing domain tests).
    pub activation: Option<std::sync::Arc<crate::component_activation::ComponentActivation>>,
    /// Set only when callback sockets were placed in `/tmp/a24-run-<hash>`.
    /// `serve` holds this host until it returns from a normal stop, so the
    /// guard's `Drop` removes that one directory on the way out. Held for
    /// that alone, never read. A crash skips `Drop`.
    /// FU: two live daemons on the same long root share the directory.
    pub(crate) _fallback_dir: Option<FallbackDirGuard>,
}

/// The one `/tmp/a24-run-<16 hex>` directory `callback_root` created for this
/// run. Removed on drop, and only when the path is still exactly that shape —
/// never another `/tmp` entry, and never a symlink.
pub(crate) struct FallbackDirGuard {
    path: std::path::PathBuf,
}

impl FallbackDirGuard {
    /// `Some` when `path` is the directory `callback_root` creates.
    #[must_use]
    pub(crate) fn from_callback_root(path: &std::path::Path) -> Option<Self> {
        is_owned_fallback(path).then(|| Self {
            path: path.to_path_buf(),
        })
    }
}

impl Drop for FallbackDirGuard {
    fn drop(&mut self) {
        remove_owned_fallback(&self.path);
    }
}

/// Direct child of `/tmp`, named `a24-run-` plus 16 lowercase hex digits.
fn is_owned_fallback(path: &std::path::Path) -> bool {
    let mut comps = path.components();
    let Some(std::path::Component::RootDir) = comps.next() else {
        return false;
    };
    let Some(std::path::Component::Normal(parent)) = comps.next() else {
        return false;
    };
    let Some(std::path::Component::Normal(name)) = comps.next() else {
        return false;
    };
    if comps.next().is_some() || parent != "tmp" {
        return false;
    }
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(hex) = name.strip_prefix("a24-run-") else {
        return false;
    };
    hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn remove_owned_fallback(path: &std::path::Path) {
    if !is_owned_fallback(path) {
        return;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            tracing::debug!(
                path = %path.display(),
                error = %err,
                "could not remove the callback fallback directory"
            );
            return;
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        tracing::debug!(
            path = %path.display(),
            "could not remove the callback fallback directory: not a real directory"
        );
        return;
    }
    if let Err(err) = std::fs::remove_dir_all(path) {
        tracing::debug!(
            path = %path.display(),
            error = %err,
            "could not remove the callback fallback directory"
        );
    }
}

/// The daemon's supervised modules: a list the shutdown closes and takes.
/// Starting a module happens under its lock, so "has the shutdown begun?" and
/// "start and register it" are one step — no module starts after
/// [`Supervisors::close`], and none started before it escapes the list it
/// returns (review of SUP-4, round 3). A module stopped by `os disable` leaves
/// the list under the same lock, its stop kept for the shutdown to wait for
/// (SUP-5).
#[derive(Default)]
pub struct Supervisors(std::sync::Mutex<Registry>);

struct Registry {
    /// `None` once the shutdown has closed the list.
    running: Option<Vec<Supervised>>,
    /// The stops `os disable` began and the shutdown has not taken yet.
    disabling: Vec<Disabling>,
    /// Every module `os disable` has asked to stop since this daemon started
    /// — so the list and a later disable can see how far that has got.
    disabled: std::collections::HashMap<String, Disabled>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            running: Some(Vec::new()),
            disabling: Vec::new(),
            disabled: std::collections::HashMap::new(),
        }
    }
}

/// A module `os disable` asked to stop: its proxy slot, to see whether it
/// still admits requests, and its supervisor's status, to see whether the
/// stop failed.
#[derive(Clone)]
pub struct Disabled {
    pub current: Arc<agent24_os_proto::drain::Current>,
    pub status: tokio::sync::watch::Receiver<agent24_os_proto::supervisor::Status>,
}

/// A stop `os disable` began: which module, what is known about the stop
/// (taken before the stop was asked for — SHUT-1b), and the task that waits
/// for it.
pub struct Disabling {
    pub name: String,
    pub record: agent24_os_proto::stop_record::StopRecordHandle,
    pub task: tokio::task::JoinHandle<()>,
}

/// What [`Supervisors::close`] hands the shutdown: every module still running,
/// and every stop a disable began and had not finished, for it to wait for
/// (and to describe in its summary: a disable that finished before is only
/// history, told in the log when it ended).
#[derive(Default)]
pub struct Closed {
    pub running: Vec<Supervised>,
    pub disabling: Vec<Disabling>,
}

impl Closed {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.running.is_empty() && self.disabling.is_empty()
    }
}

impl Supervisors {
    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the shutdown has closed the list.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.lock().running.is_none()
    }

    /// Run `start` and keep what it starts — unless the list is closed, in
    /// which case `start` does not run and this returns `None`. `start` runs
    /// under the lock and must not block (starting a supervisor only spawns
    /// its task).
    pub fn start_with<E>(
        &self,
        start: impl FnOnce() -> std::result::Result<Supervised, E>,
    ) -> Option<std::result::Result<(), E>> {
        let mut registry = self.lock();
        let list = registry.running.as_mut()?;
        Some(start().map(|s| list.push(s)))
    }

    /// The live status of each module in the list, by name — for `agent24 os
    /// list` (see `AppState::module_status`).
    #[must_use]
    pub fn statuses(
        &self,
    ) -> std::collections::HashMap<
        String,
        tokio::sync::watch::Receiver<agent24_os_proto::supervisor::Status>,
    > {
        self.lock()
            .running
            .iter()
            .flatten()
            .map(|s| (s.name.clone(), s.handle.subscribe()))
            .collect()
    }

    /// Stop one module while the daemon runs (SUP-5, hot disable): take it
    /// out of the list, ask its supervisor to drain for up to `drain` and
    /// stop, and keep that stop for the shutdown — which kills it once
    /// `cut_off` resolves, and waits for it. The stop is asked for before this
    /// returns (see [`SupervisorHandle::drain_and_stop`]), all under the lock
    /// [`Supervisors::close`] takes: a module is stopped by the shutdown or by
    /// the disable, never by both, and never by neither.
    ///
    /// The module's proxy slot, to see its generation refuse new work; `None`
    /// if nothing by that name is running (a compiled-in module, a package
    /// not started at mount, one already disabled) or the shutdown has closed
    /// the list, and so already owns it.
    ///
    /// [`SupervisorHandle::drain_and_stop`]: agent24_os_proto::supervisor::SupervisorHandle::drain_and_stop
    pub fn disable(
        &self,
        name: &str,
        drain: std::time::Duration,
        cut_off: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Option<Disabled> {
        let mut registry = self.lock();
        let list = registry.running.as_mut()?;
        let i = list.iter().position(|s| s.name == name)?;
        let Supervised {
            name,
            handle,
            current,
        } = list.swap_remove(i);
        let disabled = Disabled {
            current,
            status: handle.subscribe(),
        };
        registry.disabled.insert(name.clone(), disabled.clone());
        let record = handle.stop_record();
        let entry = name.clone();
        let stop = handle.drain_and_stop_unless(drain, cut_off);
        let task = tokio::spawn(async move {
            match stop.await {
                Ok(()) => tracing::info!("domain OS {name:?} disabled and stopped"),
                Err(e) => {
                    tracing::error!(
                        "domain OS {name:?} was disabled but did not stop cleanly: {e}"
                    );
                }
            }
        });
        registry.disabling.retain(|d| !d.task.is_finished());
        registry.disabling.push(Disabling {
            name: entry,
            record,
            task,
        });
        Some(disabled)
    }

    /// Whether `os disable` has asked to stop `name` since this daemon
    /// started — stopped, or still stopping.
    #[cfg(test)]
    pub fn is_disabled(&self, name: &str) -> bool {
        self.lock().disabled.contains_key(name)
    }

    /// Records `name` as a module `os disable` asked to stop, its stop
    /// reporting through `status` — what `disable` leaves, without a run.
    #[cfg(test)]
    pub fn mark_disabled(
        &self,
        name: &str,
        status: tokio::sync::watch::Receiver<agent24_os_proto::supervisor::Status>,
    ) {
        let current = agent24_os_proto::drain::Current::new(
            agent24_os_proto::drain::Generation::serving_package("/nonexistent".into(), None),
        );
        self.lock()
            .disabled
            .insert(name.to_owned(), Disabled { current, status });
    }

    /// A module an earlier `os disable` asked to stop.
    #[must_use]
    pub fn disabled_slot(&self, name: &str) -> Option<Disabled> {
        self.lock().disabled.get(name).cloned()
    }

    /// Whether no run of `name` can be alive under this daemon (K1-6a-G
    /// §2.5): it is not in the list, and a stop a disable began has ended
    /// with its process confirmed gone. Once the shutdown has closed the
    /// list it owns every run, so then nothing is.
    #[must_use]
    pub fn surely_stopped(&self, name: &str) -> bool {
        let registry = self.lock();
        let Some(list) = registry.running.as_ref() else {
            return false;
        };
        !list.iter().any(|s| s.name == name)
            && registry.disabled.get(name).is_none_or(|d| {
                matches!(
                    *d.status.borrow(),
                    agent24_os_proto::supervisor::Status::Stopped
                )
            })
    }

    /// design §5.1: the proxy slot of the module `name` if — and only if — it
    /// is in the running list right now. `None` for: never started, disabled
    /// in os.json, hot-disabled (`disable` already `swap_remove`d it),
    /// uninstalled, refused, and every module once the shutdown has closed
    /// the list. Read-only: clones an `Arc`, changes nothing, takes the same
    /// short lock [`Self::statuses`] takes.
    ///
    /// "In the list" only means a supervisor holds it, not that it is ready:
    /// the caller (`agent24d::scheduler_deliver::ModuleDeliverer`) still asks
    /// its `Generation` (`current.get()`) and lets `admit_request` decide
    /// Starting/Draining/Revoked — the same admission every proxied request
    /// goes through.
    #[must_use]
    pub fn running_slot(&self, name: &str) -> Option<Arc<agent24_os_proto::drain::Current>> {
        self.lock()
            .running
            .as_ref()?
            .iter()
            .find(|s| s.name == name)
            .map(|s| Arc::clone(&s.current))
    }

    pub(crate) fn restart_with_read_dir(
        &self,
        name: &str,
        dir: Option<std::path::PathBuf>,
    ) -> Option<tokio::sync::oneshot::Receiver<()>> {
        self.lock()
            .running
            .as_ref()?
            .iter()
            .find(|s| s.name == name)?
            .handle
            .restart_with_read_dir(dir)
    }

    /// Close the list and take everything in it — and the stops disables
    /// began. Later starts and disables are refused.
    pub fn close(&self) -> Closed {
        let mut registry = self.lock();
        Closed {
            running: registry.running.take().unwrap_or_default(),
            disabling: std::mem::take(&mut registry.disabling)
                .into_iter()
                .filter(|d| !d.task.is_finished())
                .collect(),
        }
    }
}

/// A module started under a supervisor. The daemon stops each before it exits
/// (see `server::stop_supervisors`); dropping one kills its module without
/// grace.
pub struct Supervised {
    pub name: String,
    pub handle: agent24_os_proto::supervisor::SupervisorHandle,
    /// Its proxy slot: which generation the proxy sends requests to.
    pub current: Arc<agent24_os_proto::drain::Current>,
}

/// Mount everything in `catalogue` under `root`, returning the combined router
/// and one report per entry.
///
/// **One pass, over the CATALOGUE rather than over constructed modules.** An
/// earlier version split the two — the caller constructed the enabled ones, called
/// this, and appended reports for the rest — and that quietly broke every global
/// invariant this loop maintains: a skipped entry did not claim its name (so two
/// disabled twins both "succeeded" and their namespaces could collide), it did not
/// pass admission (so a disabled module named `health` was reported Disabled rather
/// than Refused), and it was absent from `provided`, so a legitimate
/// `sin90: false` looked like a typo for a module the build does not have. The
/// order below is the whole design:
///
/// ```text
/// identity → admission → registry policy → construction → mount
/// ```
///
/// The returned router is NOT authenticated — the caller must fold it into the
/// kernel router before applying the auth layer (rule 4 above). It is a
/// `Router<()>`: each module has already bound its own state. `registry` decides
/// which entries are active (ME-2); `inventory` answers the declared-resource
/// check once for the whole pass.
///
/// [`mount_all`] passes no integrity refusals. [`serve`](crate::server::serve)
/// uses [`mount_all_with_refusals`] so a disabled refused package stays a
/// legal `os.json` entry. The binary crate's non-test build has no caller:
/// every other call is a test that does not pass refusals.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
pub async fn mount_all(
    catalogue: &[Installed],
    root: &Path,
    events: &crate::events::EventsHub,
    registry: std::result::Result<&crate::os_config::OsConfig, &str>,
    inventory: &dyn ModelInventory,
    memory: Option<&MemoryLease>,
    host: std::result::Result<&ProcessHost, &str>,
    approval_broker: &Arc<crate::module_approval_broker::ModuleApprovalBroker>,
    deps: CallbackDeps,
) -> (Router, Vec<MountReport>, crate::os_memory::OsMemoryCatalog) {
    mount_all_with_refusals(
        catalogue,
        root,
        events,
        registry,
        inventory,
        memory,
        host,
        approval_broker,
        &[],
        &crate::component_manifest::identity_directory(),
        deps,
        None,
    )
    .await
}

/// [`mount_all`], counting `integrity_refusals` in the registry's `provided`
/// set. The names are the component ids [`integrity_refusal_reports`] shows
/// (declared name or `dir-*`), not a second naming pass.
#[allow(clippy::too_many_arguments)]
pub async fn mount_all_with_refusals(
    catalogue: &[Installed],
    root: &Path,
    events: &crate::events::EventsHub,
    registry: std::result::Result<&crate::os_config::OsConfig, &str>,
    inventory: &dyn ModelInventory,
    memory: Option<&MemoryLease>,
    host: std::result::Result<&ProcessHost, &str>,
    // T7b/ME-3e: threaded to `mount_package` for the OOP `MethodsFor`
    // closure AND used here for the in-process `PolicyApprovalBackend` —
    // both need the SAME broker `AppState` holds, so `module-approval.*`
    // events land on the one WS hub clients are subscribed to.
    approval_broker: &Arc<crate::module_approval_broker::ModuleApprovalBroker>,
    integrity_refusals: &[agent24_os_packages::discovery::Refused],
    // The module identity directory (COMPONENT-SPEC-v1 甲.4). Attached records
    // claim their names in it first, then every admitted package claims its own.
    identity: &IdentityDirectory,
    // ME4-1.4.1 (design §10.3, v3 M-B): by VALUE, not `&CallbackDeps` — see
    // `CallbackDeps`'s own doc comment for why. Lent to each `mount_package`
    // call below as `&deps`; dropped when this function returns.
    deps: CallbackDeps,
    // `None` leaves today's grant (tests and `mount_all`). `serve` passes the
    // store to gate kernel handles on consent.
    kernel_consent: Option<&agent24_store::Store>,
) -> (Router, Vec<MountReport>, crate::os_memory::OsMemoryCatalog) {
    let mut app = Router::new();
    let mut reports = Vec::new();
    // Recorded for every module that is HANDED a partition, so a future export or
    // erase path has an explicit list instead of prefix-matching storage keys.
    let mut partitions = crate::os_memory::OsMemoryCatalog::default();
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    // Capability ids are global (REGISTRY.md): the first module in catalogue
    // order that is not refused keeps one, see [`capability_refusal`].

    // A name in the file that no build provides is a typo, and the two halves of
    // that mistake are NOT equally dangerous.
    //
    // `sin09: {"enabled": false}` looks exactly like a working config and leaves
    // `sin90` RUNNING — a config mistake that silently keeps something on, which is
    // the same failure that justifies rejecting malformed JSON. So it is treated
    // the same way: every module degrades to a 503 naming the bad entry, rather
    // than a warning in a log the user is not reading. An unknown ENABLED entry is
    // harmless by comparison (it asks for something absent, and nothing happens),
    // so that stays a warning.
    //
    // `provided` is the CATALOGUE plus integrity-refusal component ids, not
    // the constructed subset — otherwise disabling a module (including one
    // this build refused) would make its own entry look like a typo for
    // something this build does not have. `/os` uses the same ids: they are
    // the `os_reports` names, catalogue rows and [`integrity_refusal_reports`].
    let provided_names = registry_provided_names(catalogue, integrity_refusals);
    let provided: BTreeSet<&str> = provided_names.iter().map(String::as_str).collect();
    let mut registry = registry;
    let unknown_disabled: Vec<String> = registry
        .into_iter()
        .flat_map(|c| c.unknown_disabled(&provided))
        .map(str::to_owned)
        .collect();
    let typo_reason;
    if !unknown_disabled.is_empty() {
        typo_reason = format!(
            "os.json disables {unknown_disabled:?}, which this build does not \
             provide — so the module you meant to switch off is still running. \
             Delete that entry, or set \"default\": \"disabled\" to use an allow-list"
        );
        tracing::error!("{typo_reason}");
        registry = Err(typo_reason.as_str());
    }
    for named in registry.into_iter().flat_map(|c| c.named()) {
        if !provided.contains(named) {
            tracing::warn!(
                "os.json names a domain OS {named:?} that this build does not \
                 provide; the entry has no effect (typo?)"
            );
        }
    }

    // A3-2b (`docs/design/A3-ATTACHED-MODULE.md` §5.4): "与 spawn 互斥：...
    // `mount_all` 遇到与附着注册同名的包 → `MountOutcome::Refused`". A name is
    // one identity, claimed by whichever form registers it first — a package
    // discovered on disk (or compiled in) under a name `attached.json`
    // already owns is refused here, the mirror of `POST /api/v1/attached`'s
    // own 409 for the opposite direction (`crate::attached_routes`). Read
    // once per pass (cheap: `attached.json` is small and local), not
    // threaded through as a parameter — same shape as `RESERVED_KERNEL_SEGMENTS`
    // just below, a fixed set this pass checks every catalogue entry against.
    // "Cannot read" and "genuinely empty" are kept apart on purpose (pre-PR
    // review D1): a MISSING file (`config_path()` finding nothing to open,
    // or `list()`'s own "not found" case) is the true empty registry — see
    // `agent24_attach::attached::list`'s doc. A file that EXISTS but fails to parse is
    // different: silently treating that as "nothing attached" would let a
    // package steal a name this daemon actually has a live attach
    // registration for, the exact contamination this check exists to
    // prevent. So a read failure here is loud (an error, not silently
    // swallowed) and conservative would-be entries are simply not exempted —
    // `attached_names` stays whatever it already was (empty, on the first
    // failure), which matches this pass's existing behaviour for a missing
    // file and is no worse than A3-2b not existing at all for this one boot.
    replay_attached_claims(identity);

    for entry in catalogue {
        let name = entry.name.clone();
        let version = entry.version.clone();
        let namespace = agent24_domain::DomainOsManifest::declared_namespace(&name);
        let enabled_at_start = registry.ok().map(|c| c.is_enabled(&name));
        let refuse_with = |outcome: MountOutcome,
                           d9: Option<crate::component_manifest::OsD9>,
                           reports: &mut Vec<MountReport>| {
            tracing::error!("domain OS {name:?} not mounted: {outcome:?}");
            reports.push(MountReport {
                name: name.clone(),
                namespace: namespace.clone(),
                version: version.clone(),
                enabled_at_start,
                outcome,
                // Nothing was handed a `KernelCtx`, so it holds nothing. (For a
                // pre-construction refusal no manifest was read either; for a
                // post-construction one the grants were computable but never given.
                // Both hold nothing, which is what this field means.)
                granted: Vec::new(),
                resources: ResourceStatus::NotChecked,
                d9,
            });
        };
        let refuse = |why: String,
                      d9: Option<crate::component_manifest::OsD9>,
                      reports: &mut Vec<MountReport>| {
            refuse_with(MountOutcome::Refused(why), d9, reports);
        };

        // A package's manifest was read at discovery, so its list is known even
        // when the user switched it off. An in-process manifest appears only
        // after construction.
        let catalogue_d9 = match &entry.build {
            Build::Package(package) => match crate::component_manifest::OsD9::from_package(package)
            {
                Ok(d9) => Some(d9),
                Err(why) => {
                    refuse(why, None, &mut reports);
                    continue;
                }
            },
            Build::InProcess(_) => None,
        };

        // IDENTITY. The catalogue names a module before any manifest exists, so the
        // name has to satisfy the SAME rule a manifest's would — it becomes a URL
        // segment and a directory either way, and an unvalidated one could mount a
        // namespace no manifest would ever be allowed to claim.
        if version.trim().is_empty() {
            refuse(
                "the catalogue entry has an empty version; a manifest could not \
                 declare one, and this identity is reported as if it had"
                    .to_owned(),
                catalogue_d9.clone(),
                &mut reports,
            );
            continue;
        }
        if !agent24_domain::is_valid_module_name(&name) {
            refuse(
                format!(
                    "the catalogue entry {name:?} is not a usable module name; it \
                     cannot be routed or given a directory"
                ),
                catalogue_d9.clone(),
                &mut reports,
            );
            continue;
        }
        // Claim the name before anything observable, so a duplicate can
        // never open a store, build routes or leave a namespace behind. The claim
        // is held for the whole pass even by a REFUSED entry: a name rejected once
        // stays rejected rather than being handed to the next asker. (The loop is
        // sequential — there is no race to lose; the point is ORDER, so that a
        // later rejection never has to undo work.)
        if !claimed.insert(name.clone()) {
            refuse(
                format!("another module already claims the name {name:?}"),
                catalogue_d9.clone(),
                &mut reports,
            );
            continue;
        }

        // A user-installed package may not carry a builtin component name:
        // `/components` lists the builtins itself, and a package named `hyphae`
        // would otherwise pass for the provider of Hyphae's capabilities. The
        // bundled Documents package is the one exception (by digest).
        // A compiled-in entry is part of this binary; a package is identified by
        // its directory.
        let origin = match &entry.build {
            Build::Package(package) => package_origin(&package.dir),
            Build::InProcess(_) => Origin::Kernel,
        };
        if matches!(entry.build, Build::Package(_))
            && identity.origin_conflict(&name, &origin).is_some()
        {
            refuse_with(
                MountOutcome::RefusedFor(
                    RefusalReason::ReservedComponentName,
                    format!("the package name {name:?} is reserved for another module"),
                ),
                catalogue_d9
                    .clone()
                    .map(crate::component_manifest::OsD9::without_provides),
                &mut reports,
            );
            continue;
        }
        // ADMISSION, before policy. A name that could never be mounted is refused
        // whether or not the user switched it on, because "disabled" would
        // otherwise CONCEAL it: turning it back on would fail in a way the earlier
        // report gave no hint of. It also stops two truths at once — an entry named
        // `health` reported Disabled while `/api/v1/health` answered 200.
        if is_reserved_kernel_segment(&name) {
            refuse(
                format!(
                    "the name {name:?} is a kernel route segment; mounting it would \
                     panic the daemon on an overlapping route"
                ),
                catalogue_d9.clone(),
                &mut reports,
            );
            continue;
        }
        if held_by_attached(identity, &name) {
            refuse(
                "registered as an attached module".to_owned(),
                catalogue_d9.clone(),
                &mut reports,
            );
            continue;
        }
        // A user-installed manifest may not declare a reserved capability id
        // (docs/capabilities/REGISTRY.md), nor one an earlier module declared.
        // Admission, like the checks above: a disabled package is refused too,
        // so "disabled" cannot hide it.
        if let Some(d9) = &catalogue_d9
            && let Some((reason, why)) = capability_refusal(identity, d9, &reports)
        {
            refuse_with(
                MountOutcome::RefusedFor(reason, why),
                catalogue_d9
                    .clone()
                    .map(crate::component_manifest::OsD9::without_provides),
                &mut reports,
            );
            continue;
        }
        // Admitted: the package holds its id from here on, whatever the policy
        // below decides, so no other form can register the same id.
        if matches!(entry.build, Build::Package(_))
            && let Err(conflict) = identity.claim(&name, origin, &d9_provide_ids(&catalogue_d9))
        {
            refuse(
                format!("the identity directory refuses {name:?}: {conflict:?}"),
                catalogue_d9.clone(),
                &mut reports,
            );
            continue;
        }
        // POLICY: an unreadable registry, then the user's switch. Neither
        // CONSTRUCTS anything — which is what lets a user switch off a module whose
        // constructor is what breaks the daemon.
        //
        // An unreadable `os.json` degrades every admissible entry rather than
        // mounting it. Falling back to defaults would mount something the user had
        // switched off; mounting nothing would answer 404, which reads as "this
        // feature is gone". A 503 naming the config is the only answer that is both
        // safe and legible.
        if let Err(why) = registry {
            let reason = format!("os.json could not be read ({why}); refusing to guess");
            tracing::error!("domain OS {name:?}: {reason}");
            app = registry_invalid_namespace(app, &namespace, why);
            reports.push(MountReport {
                name,
                namespace,
                version,
                enabled_at_start,
                outcome: MountOutcome::Degraded(reason),
                granted: Vec::new(),
                resources: ResourceStatus::NotChecked,
                d9: catalogue_d9.clone(),
            });
            continue;
        }
        if !registry.is_ok_and(|c| c.is_enabled(&name)) {
            tracing::info!("domain OS {name:?} is disabled in os.json; {namespace}/* will 503");
            app = disabled_namespace(app, &namespace, &name);
            reports.push(MountReport {
                name,
                namespace,
                version,
                enabled_at_start,
                outcome: MountOutcome::Disabled,
                granted: Vec::new(),
                resources: ResourceStatus::NotChecked,
                d9: catalogue_d9.clone(),
            });
            continue;
        }

        // A PACKAGE is started, not constructed: its own path from here.
        let build = match &entry.build {
            Build::Package(package) => {
                let kernel_names: Vec<String> = package
                    .manifest
                    .kernel_capabilities()
                    .iter()
                    .map(|cap| cap.as_str().to_owned())
                    .collect();
                let operations = crate::component_routes::kernel_consent_operations(&name);
                let narrowed = crate::kernel_consent::narrow_for_mount(
                    kernel_consent,
                    crate::kernel_consent::classify(package),
                    &name,
                    package.signing_team.as_deref(),
                    &kernel_names,
                    &operations,
                )
                .await;
                let (next, report) = mount_package(
                    app,
                    package,
                    MountTarget {
                        name,
                        namespace,
                        version,
                        enabled_at_start,
                        d9: catalogue_d9,
                    },
                    root,
                    events,
                    inventory,
                    memory,
                    &mut partitions,
                    host,
                    approval_broker,
                    &deps,
                    narrowed,
                    None,
                )
                .await;
                if report.outcome == MountOutcome::Mounted
                    && let Some(store) = kernel_consent
                {
                    crate::skill_routes::scan_package_skills(store, &report.name, &package.dir)
                        .await;
                }
                app = next;
                reports.push(report);
                continue;
            }
            Build::InProcess(build) => build,
        };

        // CONSTRUCTION. A failure here degrades this entry and nothing else — and
        // it still has a name and a namespace, so `agent24 os disable` can reach it.
        let module = match build() {
            Ok(m) => m,
            Err(why) => {
                let reason = format!("could not be constructed: {why}");
                tracing::error!("domain OS {name:?} {reason}");
                app = degraded_namespace(app, &namespace, &name);
                reports.push(MountReport {
                    name,
                    namespace,
                    version,
                    enabled_at_start,
                    outcome: MountOutcome::Degraded(reason),
                    granted: Vec::new(),
                    resources: ResourceStatus::NotChecked,
                    d9: None,
                });
                continue;
            }
        };

        let manifest = module.manifest();
        // Construction succeeded, so the list is known even though the module is
        // about to be refused. `catalogue_d9` is still `None` for an in-process
        // entry: that value is only for refusals that happen before `build()`.
        let manifest_d9 = Some(crate::component_manifest::OsD9::from_manifest(manifest));
        // The catalogue named it before it existed, so the two can disagree — and a
        // module whose manifest claims a DIFFERENT name would be routed under one
        // identity while emitting events under another.
        if manifest.name() != name {
            refuse(
                format!(
                    "the catalogue lists it as {name:?} but its manifest says {:?}",
                    manifest.name()
                ),
                manifest_d9.clone(),
                &mut reports,
            );
            continue;
        }
        // The VERSION too: the catalogue's copy is what `agent24 os` reports for an
        // entry that was never constructed, so a mismatch would have the API state
        // one version while the running module is another.
        if manifest.version() != version {
            refuse(
                format!(
                    "the catalogue lists {name:?} at version {version:?} but its \
                     manifest says {:?}",
                    manifest.version()
                ),
                manifest_d9.clone(),
                &mut reports,
            );
            continue;
        }
        // A compiled-in entry is mounted in process, so its manifest must say
        // so. Out-of-process modules come from packages (`Build::Package`).
        if !manifest.is_mountable_in_process() {
            refuse(
                "a compiled-in module's manifest declares an out-of-process \
                 provider; out-of-process modules are installed as packages"
                    .to_owned(),
                manifest_d9.clone(),
                &mut reports,
            );
            continue;
        }

        if let Some(d9) = &manifest_d9
            && let Some((reason, why)) = capability_refusal(identity, d9, &reports)
        {
            refuse_with(
                MountOutcome::RefusedFor(reason, why),
                manifest_d9.map(crate::component_manifest::OsD9::without_provides),
                &mut reports,
            );
            continue;
        }
        let granted = requires::resolve(
            &RequiresSpec::from_manifest(manifest),
            GrantForm::InProcess.host_cap(),
            Consent::FirstPartyEnabled,
        )
        .granted;
        let granted_names: Vec<String> = granted.iter().map(|c| c.as_str().to_owned()).collect();

        // The module's directory is DERIVED from its validated name, never from
        // the string its manifest declared.
        let dir = manifest.data_dir_under(root);
        // Two distinct failures, reported distinctly: an unwritable or symlinked
        // module directory is NOT "the store failed to open", and telling an
        // operator the wrong one sends them to the wrong file.
        let opened = match prepare_dir(&dir).await {
            Ok(()) => module
                .open_store(&dir)
                .await
                .map_err(|e| format!("store failed to open: {e}")),
            Err(e) => Err(e),
        };

        if let Err(why) = opened {
            // Degrade THIS module: the kernel's own 503, not the module's.
            tracing::error!("domain OS {name:?} unavailable ({why}); {namespace}/* will 503");
            app = degraded_namespace(app, &namespace, &name);
            reports.push(MountReport {
                name,
                namespace,
                version,
                enabled_at_start,
                outcome: MountOutcome::Degraded(why),
                // Empty because no `KernelCtx` was ever handed over: these would
                // have been its grants, but it never got them. `granted` means what
                // a LIVE module holds, and nothing else.
                granted: Vec::new(),
                resources: ResourceStatus::NotChecked,
                d9: Some(crate::component_manifest::OsD9::from_manifest(manifest)),
            });
            continue;
        }

        // Only NOW — an admitted, enabled module whose store actually opened — is
        // its declared-resource status a fact worth reporting. Checking earlier
        // meant a module that then failed to open still carried `MissingModels`,
        // and the startup log said "it is mounted" about something that was not.
        let resources = check_resources(inventory, manifest.requires_models());

        // The sink's EXISTENCE is the capability: build one only when events were
        // actually granted, and name it from the MANIFEST, never a local string.
        let sink = granted.has(Capability::Events).then(|| {
            EventSink::new(
                manifest,
                Arc::new(HubBroadcast(events.clone())) as Arc<dyn EventBroadcast>,
            )
        });
        // Same shape for memory: the HANDLE is the capability. A module that did
        // not ask for it, or that the kernel has no base to lend, gets `None` —
        // not an unusable object it has to remember to check.
        // Carries `lease` alongside the lend result (rather than
        // re-deriving it from `memory` afterwards) so the `mark_mounted`
        // call below needs no `Option::expect` — `scoped_lend` being `Some`
        // is then a type-level guarantee that a lease is right there with it.
        let scoped_lend = match (granted.has(Capability::Memory), memory) {
            (true, Some(lease)) => lease
                .lend(manifest, &partitions)
                .await
                .map(|(s, p)| (s, p, lease)),
            _ => None,
        };
        let scoped = scoped_lend.as_ref().map(|(s, ..)| s.clone());
        // Same shape again for approval (T7b/ME-3e): the requester's
        // EXISTENCE is the capability, built only when granted, and it uses
        // the SAME `ModuleApprovalBroker` as every other mount path (proxy
        // wire, REST) — one table, one set of WS pushes.
        let approval = granted.has(Capability::Approval).then(|| {
            agent24_domain::ApprovalRequester::new(
                manifest,
                Arc::new(PolicyApprovalBackend(approval_broker.clone()))
                    as Arc<dyn agent24_domain::ApprovalBackend>,
            )
        });
        // `granted` must name what the module ACTUALLY holds, not what policy
        // would have allowed — the invariant #134 established for every other
        // capability. A lease refused because its partition could not be recorded
        // is a withheld capability, so it must not still be reported as granted.
        let granted_names: Vec<String> = granted_names
            .into_iter()
            .filter(|c| c != Capability::Memory.as_str() || scoped.is_some())
            .collect();
        let ctx: Arc<dyn KernelCtx> = Arc::new(crate::os_memory::MemoryCtx {
            sink,
            memory: scoped,
            approval,
        });

        tracing::info!("domain OS {name:?} mounted at {namespace} (grants: {granted_names:?})");
        app = app.nest(&namespace, module.routes(ctx));
        // T8.5c-W-mount decision 5 (H1): only mark this partition "mounted"
        // now that the route is actually nested — not right after `lend()`
        // succeeded, which is what let a mount that failed AFTER `lend()`
        // still get recorded as "just active" in the durable catalog.
        if let Some((_, partition, lease)) = scoped_lend {
            partitions
                .mark_mounted(partition, &lease.kv, &agent24_memory::SystemClock)
                .await;
        }
        reports.push(MountReport {
            name,
            namespace,
            version,
            enabled_at_start,
            outcome: MountOutcome::Mounted,
            granted: granted_names,
            resources,
            d9: Some(crate::component_manifest::OsD9::from_manifest(manifest)),
        });
    }

    let app = match host.ok().and_then(|h| h.activation.clone()) {
        Some(activation) => app.layer(axum::middleware::from_fn(move |req, next| {
            let activation = activation.clone();
            async move { crate::component_activation::admit(activation, req, next).await }
        })),
        None => app,
    };
    (app, reports, partitions)
}

/// The identity `mount_all` already admitted, for the entry being mounted.
struct MountTarget {
    name: String,
    namespace: String,
    version: String,
    enabled_at_start: Option<bool>,
    d9: Option<crate::component_manifest::OsD9>,
}

/// Builds the `MethodsFor` closure `mount_package` hands to `supervise()` —
/// called once per generation (mount, and every restart after a crash).
/// Extracted into its own function (ME4-1.4.1, review round 2 M2) so a test
/// can call it directly and invoke the returned closure TWICE without
/// spawning a real subprocess or forcing a real crash-restart — the only way
/// to actually exercise (and mutation-test) the structural property this
/// function's own comments describe: `memory_entitlement`/`scheduler_limiter`/
/// `scheduler`/`model_grant` are captured ONCE, outside the
/// `move |generation| {…}` closure, and merely `.clone()`d on each
/// invocation — so a restarted generation sees the SAME
/// `Arc<RateLimiter>`/entitlement/scheduler handle/`ModelGrant` (which itself
/// carries the mount-lifetime rate limiter and per-module health table, ME4-S2
/// design §5.1), never a freshly built one. `_a24/events/emit`'s own `limiter`
/// is the deliberate contrast: built INSIDE the closure, so a restart always
/// gets a full bucket.
///
/// `pub(crate)`, not private: `agent24_attach::attach_registry` (A3-2b) builds an
/// attached module's `Methods` the same way a mounted package's are built —
/// the closure this returns is agnostic to WHICH kind of `Generation` it is
/// handed (`Process` or `Attached`), so there is no reason for A3 to grow a
/// second copy.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_methods_for(
    name: String,
    granted: Grants,
    event_sink: Option<Arc<EventSink>>,
    approval_broker: Arc<crate::module_approval_broker::ModuleApprovalBroker>,
    memory_entitlement: crate::os_memory::MemoryEntitlement,
    scheduler: Arc<agent24_scheduler::Scheduler>,
    // ME4-4.2.2b2 (design §2.4): built once by `mount_package` via
    // `crate::model_callback::model_grant`, `None` unless the module both
    // requested and was granted `Capability::Models` AND this daemon has
    // model deps configured. `_a24/model/complete` is registered
    // UNCONDITIONALLY below regardless of which; the handler itself turns
    // `None` into `forbidden` (same shape as the approval/events/scheduler
    // methods above — capability gating lives inside `call()`).
    model_grant: Option<crate::model_callback::ModelGrant>,
    assistant_grant: Option<crate::assistant_callback::AssistantGrant>,
    net_access: Option<crate::net_callback::NetAccess>,
    net_audit: Option<agent24_store::Store>,
) -> agent24_os_proto::supervisor::MethodsFor {
    // ME4-1.4.1 (design §6.4, v2 M3): ONE token bucket per MOUNT — built
    // here, outside the closure below, exactly like `memory_entitlement`
    // (this function's own parameter, already built once by the caller) and
    // unlike `_a24/events/emit`'s limiter (rebuilt every generation, see the
    // comment at its own construction below). Capacity 300 / refill 1 per
    // second, reused across every restart generation of this module: a
    // module that reconciles all 256 keys right after a crash-restart must
    // not find its quota already spent by the generation that just died.
    let scheduler_limiter = Arc::new(crate::events_emit::RateLimiter::new(
        crate::scheduler_callback::SCHEDULER_RATE_CAPACITY,
        crate::scheduler_callback::SCHEDULER_RATE_REFILL_PER_SEC,
    ));
    Arc::new(
        move |generation: &Arc<agent24_os_proto::drain::Generation>| {
            // This inner clone itself only lives to the end of THIS
            // `MethodsFor` call — the returned `Methods` does not carry it
            // anywhere. What actually persists across restarts is the OUTER
            // `memory_entitlement` parameter above: it is captured by THIS
            // `move` closure once, and the closure itself (`Arc<dyn Fn>`) is
            // what the supervisor loop holds for the module's whole
            // supervised lifetime, calling it once per generation. Each of
            // the three `_a24/memory/private/*` Handlers below reads from a
            // clone made HERE, inside the closure body — so a restarted
            // generation's Handlers still see the same mount-time
            // `Arc<RateLimiter>`/`Arc<Semaphore>` (T8.5c-W-mount decision
            // 3/4), never a freshly-built one.
            let memory_entitlement = memory_entitlement.clone();
            // A fresh bucket every time this closure runs — once per
            // generation, i.e. once per (re)start. Building it outside the
            // closure and cloning the `Arc` in would let a restarted module
            // inherit whatever quota the previous generation had already
            // spent (Codex round 3 Medium 2).
            let limiter = Arc::new(crate::events_emit::RateLimiter::new(
                crate::events_emit::EVENTS_RATE_CAPACITY,
                crate::events_emit::EVENTS_RATE_REFILL_PER_SEC,
            ));
            // ME4-1.4.1: the OUTER `scheduler_limiter`/`scheduler` bindings
            // persist across restarts (same shape as `memory_entitlement`
            // just above) — cloned in here so each generation's Handlers
            // still read the one mount-lifetime token bucket and the one
            // `Arc<Scheduler>` handle.
            let scheduler_limiter = scheduler_limiter.clone();
            let scheduler = scheduler.clone();
            // ME4-4.2.2b2: same shape as `scheduler` just above — the OUTER
            // `model_grant` (built once per mount, outside this closure)
            // persists across restarts; cloning it here (an `Option<ModelGrant>`
            // whose fields are themselves `Arc`s) gives every generation the
            // SAME rate limiter and per-module health table, never a fresh one
            // (design §5: "限流桶不能被崩溃重置").
            let model_grant = model_grant.clone();
            let net_access = net_access.clone();
            let net_audit = net_audit.clone();
            let name = name.clone();
            let granted = granted.clone();
            let event_sink = event_sink.clone();
            let approval_broker = approval_broker.clone();
            // T7b/ME-3e: the three approval methods are registered
            // UNCONDITIONALLY, exactly like `_a24/events/emit` above —
            // capability gating happens INSIDE each handler's `call()`,
            // not by conditionally registering the method (design doc
            // decision 4).
            agent24_os_proto::rpc::Methods::none()
                .with(
                    "_a24/events/emit",
                    Arc::new(crate::events_emit::EventsEmitHandler {
                        generation: generation.clone(),
                        name: name.clone(),
                        granted: granted.clone(),
                        sink: event_sink.clone(),
                        limiter,
                    }),
                )
                .with(
                    "_a24/approval/gate",
                    Arc::new(crate::approval_callback::ApprovalSubmitHandler {
                        generation: generation.clone(),
                        module: name.clone(),
                        granted: granted.clone(),
                        kind: agent24_protocol::ModuleApprovalKind::Gate,
                        broker: approval_broker.clone(),
                    }),
                )
                .with(
                    "_a24/approval/advise",
                    Arc::new(crate::approval_callback::ApprovalSubmitHandler {
                        generation: generation.clone(),
                        module: name.clone(),
                        granted: granted.clone(),
                        kind: agent24_protocol::ModuleApprovalKind::Advise,
                        broker: approval_broker.clone(),
                    }),
                )
                .with(
                    "_a24/approval/status",
                    Arc::new(crate::approval_callback::ApprovalStatusHandler {
                        module: name.clone(),
                        granted: granted.clone(),
                        broker: approval_broker.clone(),
                    }),
                )
                // T8.5c-W-wire decision W4: registered UNCONDITIONALLY,
                // exactly like `_a24/events/emit`/the three approval
                // methods above — `entitlement.private_handle()` is
                // checked INSIDE each handler's `call()` (mount design
                // §2.1), not by conditionally registering the method.
                // `_a24/memory/scoped/*` (decision W6) is deliberately
                // NOT registered anywhere in this crate — see
                // `memory_callback`'s module doc.
                .with(
                    "_a24/memory/private/remember",
                    Arc::new(crate::memory_callback::RememberHandler {
                        generation: generation.clone(),
                        entitlement: memory_entitlement.clone(),
                    }),
                )
                .with(
                    "_a24/memory/private/recall",
                    Arc::new(crate::memory_callback::RecallHandler {
                        generation: generation.clone(),
                        entitlement: memory_entitlement.clone(),
                    }),
                )
                .with(
                    "_a24/memory/private/recent",
                    Arc::new(crate::memory_callback::RecentHandler {
                        generation: generation.clone(),
                        entitlement: memory_entitlement.clone(),
                    }),
                )
                // ME4-1.4.1 (design §6.4/§6.5): registered UNCONDITIONALLY,
                // exactly like the memory/approval/events methods above —
                // `granted.has(Capability::Scheduler)` is checked INSIDE
                // each handler's `call()`, not by conditionally registering
                // the method.
                .with(
                    "_a24/scheduler/upsert",
                    Arc::new(crate::scheduler_callback::SchedulerUpsertHandler {
                        generation: generation.clone(),
                        owner: name.clone(),
                        granted: granted.clone(),
                        scheduler: scheduler.clone(),
                        limiter: scheduler_limiter.clone(),
                    }),
                )
                .with(
                    "_a24/scheduler/delete",
                    Arc::new(crate::scheduler_callback::SchedulerDeleteHandler {
                        generation: generation.clone(),
                        owner: name.clone(),
                        granted: granted.clone(),
                        scheduler: scheduler.clone(),
                        limiter: scheduler_limiter.clone(),
                    }),
                )
                .with(
                    "_a24/scheduler/list",
                    Arc::new(crate::scheduler_callback::SchedulerListHandler {
                        generation: generation.clone(),
                        owner: name.clone(),
                        granted: granted.clone(),
                        scheduler: scheduler.clone(),
                        limiter: scheduler_limiter.clone(),
                    }),
                )
                // Both callbacks are registered even without grants; their
                // handlers return forbidden when capability admission refused.
                .with(
                    "_a24/assistant/chat",
                    Arc::new(crate::assistant_callback::AssistantChatHandler {
                        generation: generation.clone(),
                        grant: assistant_grant.clone(),
                    }),
                )
                .with(
                    "_a24/model/complete",
                    Arc::new(crate::model_callback::ModelCompleteHandler {
                        generation: generation.clone(),
                        grant: model_grant.clone(),
                    }),
                )
                // R-18: registered even without `net`; the handler refuses.
                .with(
                    crate::net_callback::NET_FETCH,
                    Arc::new(crate::net_callback::NetFetchHandler {
                        generation: generation.clone(),
                        module: name.clone(),
                        access: net_access,
                        audit: net_audit,
                    }),
                )
        },
    )
}

/// Mount one admitted, enabled package: start it under a supervisor — kept in
/// `host.supervisors` — and put the kernel's proxy in front of it. Returns the
/// router and the report.
///
/// The same outcomes as a compiled-in module, for the same reasons: a manifest
/// that disagrees with its entry is Refused (no routes); a directory that cannot
/// be prepared, or a daemon that cannot start processes at all, is Degraded
/// (the kernel's 503). A package that is started is Mounted from the kernel's
/// side — its namespace answers `503 module_not_ready` until the module's
/// handshake, and after a crash while it restarts; the supervisor's status says
/// which.
#[allow(clippy::too_many_arguments)]
async fn mount_package(
    app: Router,
    package: &Package,
    target: MountTarget,
    root: &Path,
    events: &crate::events::EventsHub,
    inventory: &dyn ModelInventory,
    memory: Option<&MemoryLease>,
    partitions: &mut crate::os_memory::OsMemoryCatalog,
    host: std::result::Result<&ProcessHost, &str>,
    approval_broker: &Arc<crate::module_approval_broker::ModuleApprovalBroker>,
    // ME4-1.4.1 (design §10.3): borrowed, never by value — `CallbackDeps`
    // itself is only dropped when `mount_all` returns.
    deps: &CallbackDeps,
    // `None` keeps the resolver grant (exempt, or no consent store).
    // `Some` is the only set of kernel names this package may hold.
    kernel_allowed: Option<BTreeSet<String>>,
    // `Some` is the proxy already nested for this name. Do not build a second
    // `Current` and do not nest another route. `None` is the startup mount.
    bound: Option<Arc<agent24_os_proto::drain::Current>>,
) -> (Router, MountReport) {
    let MountTarget {
        name,
        namespace,
        version,
        enabled_at_start,
        d9,
    } = target;
    // Unchanged (Codex round 2 High 2): `Refused`/`Degraded` never had a
    // `KernelCtx` handed over, so `granted` stays `Vec::new()` for both — only
    // the `Mounted` branch, built separately below, carries `granted_names`.
    let manifest = &package.manifest;
    let report = |outcome: MountOutcome, resources: ResourceStatus| MountReport {
        name: name.clone(),
        namespace: namespace.clone(),
        version: version.clone(),
        enabled_at_start,
        outcome,
        granted: Vec::new(),
        resources,
        d9: d9.clone(),
    };
    let refused = |why: String| {
        tracing::error!("domain OS {name:?} not mounted: {why}");
        report(MountOutcome::Refused(why), ResourceStatus::NotChecked)
    };
    // The catalogue entry was made from this manifest, so these agree unless
    // the entry was built by hand — checked anyway, as for a compiled-in module.
    if manifest.name() != name || manifest.version() != version {
        return (
            app,
            refused(format!(
                "the catalogue lists {name:?} v{version} but its manifest says {:?} v{}",
                manifest.name(),
                manifest.version()
            )),
        );
    }
    let Some(command) = manifest
        .spawn()
        .filter(|_| !manifest.is_mountable_in_process())
    else {
        return (
            app,
            refused(
                "a package on disk must declare an out-of-process provider with a \
                 spawn command; in-process modules are compiled in"
                    .to_owned(),
            ),
        );
    };
    let degraded = |app: Router, why: String| {
        tracing::error!("domain OS {name:?} unavailable ({why}); {namespace}/* will 503");
        (
            degraded_namespace(app, &namespace, &name),
            report(MountOutcome::Degraded(why), ResourceStatus::NotChecked),
        )
    };
    let host = match host {
        Ok(h) => h,
        Err(why) => {
            return degraded(
                app,
                format!("this daemon cannot start out-of-process modules: {why}"),
            );
        }
    };
    const SHUTTING_DOWN: &str = "the daemon is shutting down";
    if host.supervisors.is_closed() {
        return degraded(app, SHUTTING_DOWN.to_owned());
    }
    // Scan finished and the token fired before `close()` took the list.
    // Do not prepare a data directory, do not start a supervisor, and do
    // not publish the proxy route. A 503 namespace would still be a route.
    if host.shutdown.is_cancelled() {
        return (
            app,
            report(
                MountOutcome::Degraded(SHUTTING_DOWN.to_owned()),
                ResourceStatus::NotChecked,
            ),
        );
    }
    let Some(snapshot) = &d9 else {
        return (app, refused("missing package permissions".into()));
    };
    let data_dir = manifest.data_dir_under(root);
    if let Err(why) = prepare_dir(&data_dir).await {
        return degraded(app, why);
    }
    let resources = check_resources(inventory, manifest.requires_models());

    // T7a/ME-3e: computed once, before `supervise` — `Offer` and the
    // `MethodsFor` closure both need it, and it must be the SAME `Grants` that
    // ends up in `MountReport.granted` below (judgement 10's consistency).
    let granted = requires::intersect_consented(
        requires::resolve(
            &RequiresSpec::from_manifest(manifest),
            GrantForm::OutOfProcess.host_cap(),
            Consent::FirstPartyEnabled,
        )
        .granted,
        kernel_allowed.as_ref(),
    );
    let broadcast: Arc<dyn EventBroadcast> = Arc::new(HubBroadcast(events.clone()));
    let event_sink = granted
        .has(Capability::Events)
        .then(|| Arc::new(EventSink::new(manifest, broadcast)));
    // T8.5c-W-mount decision 4: only try to lend when this lease's store has
    // OOP admission budget to offer (`admission()` is `None` for the
    // ephemeral pool) — two different reasons to end up with nothing
    // (`memory` is `None`, or it is `Some` but has no admission), same
    // observable result either way: `memory_lend` is `None`.
    // Carries `lease` alongside the result (rather than re-deriving it from
    // `memory` where `mark_mounted` is called below) so that call needs no
    // `Option::expect` — `memory_lend` being `Some` is a type-level
    // guarantee that a lease is right there with it.
    let memory_lend: Option<(
        Arc<crate::os_memory::OsScopedMemory>,
        crate::os_memory::OsMemoryPartition,
        Arc<tokio::sync::Semaphore>,
        &MemoryLease,
    )> = if granted.has(Capability::Memory) {
        match memory.and_then(|lease| lease.admission().map(|admission| (lease, admission))) {
            Some((lease, admission)) => lease
                .lend(manifest, partitions)
                .await
                .map(|(scoped, partition)| (scoped, partition, admission, lease)),
            None => None,
        }
    } else {
        None
    };
    let memory_entitlement = crate::os_memory::build_private_memory_entitlement(
        memory_lend
            .as_ref()
            .map(|(scoped, _partition, admission, _lease)| (scoped.clone(), admission.clone())),
    );
    let memory_grant = crate::os_memory::memory_grant_name(&memory_entitlement);
    // ME4-4.2.2b2 (design §2.4): `None` unless BOTH the module requested and
    // was granted `Capability::Models` AND this daemon built model deps
    // (`deps.models` — `None` only in tests that don't wire a router; `serve()`
    // always builds one). Built once here, outside `build_methods_for`'s
    // `MethodsFor` closure, same reason as `memory_entitlement` above.
    let model_grant = crate::model_callback::model_grant(
        &name,
        manifest.model_access(),
        &granted,
        deps.models.as_ref(),
    );
    // `granted` must name what the module ACTUALLY holds (invariant #134),
    // so a `granted.has(Capability::Memory)` that did not turn into a real
    // handle (`lend()` failed, or ephemeral has no admission) must not
    // appear here — the same rule the in-process path already applies via
    // `scoped.is_some()`. Same rule for `models` via `model_grant.is_some()`.
    let assistant_grant =
        crate::assistant_callback::assistant_grant(&name, &granted, deps.assistant.as_ref());
    let net_access = crate::net_callback::net_access(
        &name,
        manifest.requires_apis(),
        &granted,
        deps.net_audit.as_ref(),
    );
    let granted_names: Vec<String> = granted
        .iter()
        .map(|c| c.as_str().to_owned())
        .filter(|c| c != Capability::Memory.as_str() || memory_grant.is_some())
        .filter(|c| c != Capability::Models.as_str() || model_grant.is_some())
        .filter(|c| c != Capability::Assistant.as_str() || assistant_grant.is_some())
        .filter(|c| c != Capability::Net.as_str() || net_access.is_some())
        .collect();
    // T7b/ME-3e: additive, not if/else (design doc §"现状" 1) — a module
    // granted ONLY `approval` (not `events`) must still get a non-empty
    // `Offer`, which an if/else between the two prefixes could never produce.
    let mut provides = Vec::new();
    if granted.has(Capability::Events) {
        provides.push("_a24/events/".to_owned());
    }
    if granted.has(Capability::Approval) {
        provides.push("_a24/approval/".to_owned());
    }
    if memory_grant.is_some() {
        provides.push("_a24/memory/private/".to_owned());
    }
    // ME4-1.4.1 (design §6.5): additive, same rule as the three above — a
    // module granted ONLY `scheduler` still gets it listed.
    if granted.has(Capability::Scheduler) {
        provides.push("_a24/scheduler/".to_owned());
    }
    // ME4-4.2.2b2 (design §2.4): additive, same rule — a module granted ONLY
    // `models` still gets it listed. `provides` names a capability exactly
    // when `model_grant` is `Some`, never merely because `granted.has(..)`.
    if model_grant.is_some() {
        provides.push("_a24/model/".to_owned());
    }
    if assistant_grant.is_some() {
        provides.push("_a24/assistant/".into());
    }
    if net_access.is_some() {
        provides.push(crate::net_callback::NET_OFFER_PREFIX.into());
    }
    let offer = agent24_os_proto::initialize::Offer { provides };
    let methods_for: agent24_os_proto::supervisor::MethodsFor = build_methods_for(
        name.clone(),
        granted.clone(),
        event_sink.clone(),
        approval_broker.clone(),
        memory_entitlement.clone(),
        deps.scheduler.clone(),
        model_grant,
        assistant_grant,
        net_access,
        deps.net_audit.clone(),
    );

    let (current, prebound) = match bound {
        Some(current) => (current, true),
        None => (
            agent24_os_proto::drain::Current::new(agent24_os_proto::drain::Generation::starting()),
            false,
        ),
    };
    let spec = agent24_os_proto::supervisor::ModuleSpec {
        name: name.clone(),
        command: package.first_party_identity().unwrap_or(command).clone(),
        package_dir: package.dir.clone(),
        data_dir,
        extra_read_dir: crate::module_read_dir::for_launch(root, &name),
        manifest_digest: package.digest.clone(),
        trampoline: host.trampoline.clone(),
        // Use the same permission snapshot as routing for every restart.
        sandbox: snapshot.permissions.host.sandbox.clone(),
    };
    // FU-61: re-checked right before every restart, not just at this mount —
    // `agent24-os-proto` stays unaware of `agent24-os-packages`'s on-disk
    // format (`ModuleSpec` already treats `package_dir`/`manifest_digest` as
    // opaque values), so the check itself lives here and travels in as an
    // opaque closure.
    // Cancel stops the hash. `Err` — including `cancelled` — is not a
    // finished check: the supervisor must not spawn. A shutdown is not a
    // hash mismatch, and a matching stat is not a reason to skip the hash.
    let shutdown = host.shutdown.clone();
    let signature = host.signature.clone();
    let package_check: agent24_os_proto::supervisor::PackageCheck = Arc::new(move |spec| {
        match agent24_os_packages::discovery::recheck_with_policy(
            &spec.package_dir,
            &spec.manifest_digest,
            &shutdown,
            &signature,
        ) {
            Ok(()) => None,
            Err(agent24_os_packages::discovery::RecheckError::Cancelled) => {
                Some(agent24_os_proto::supervisor::PackageFailure::cancelled())
            }
            Err(agent24_os_packages::discovery::RecheckError::Failed { integrity, message }) => {
                Some(agent24_os_proto::supervisor::PackageFailure {
                    message,
                    code: integrity.map(agent24_components::integrity::IntegrityReason::code),
                })
            }
        }
    });
    // `prepare_dir` and the lends above can outlive the cancel check that
    // ran before them. A token that fired in that gap must not register a
    // supervisor or publish the namespace — the same report as that earlier
    // check. `is_closed` above stays the 503 path; this is the token.
    if host.shutdown.is_cancelled() {
        return (
            app,
            report(
                MountOutcome::Degraded(SHUTTING_DOWN.to_owned()),
                ResourceStatus::NotChecked,
            ),
        );
    }
    // First spawn is not covered by the scan hash. An eager mount rechecks
    // here, before any route exists. A deferred mount leaves that hash to
    // `package_check` (attempt 1, before the process, and again before every
    // restart). `retain_rechecked` already ran before tools were registered.
    // Admission, the resource check, the data directory, and grants stay here.
    if host.activation.is_none() {
        let checked = {
            let dir = spec.package_dir.clone();
            let digest = spec.manifest_digest.clone();
            let shutdown = host.shutdown.clone();
            let signature = host.signature.clone();
            tokio::task::spawn_blocking(move || {
                agent24_os_packages::discovery::recheck_with_policy(
                    &dir, &digest, &shutdown, &signature,
                )
            })
            .await
        };
        match checked {
            Ok(Ok(())) => {}
            Ok(Err(agent24_os_packages::discovery::RecheckError::Cancelled)) => {
                return (
                    app,
                    report(
                        MountOutcome::Degraded(SHUTTING_DOWN.to_owned()),
                        ResourceStatus::NotChecked,
                    ),
                );
            }
            Ok(Err(agent24_os_packages::discovery::RecheckError::Failed {
                integrity,
                message,
            })) => {
                let outcome = match integrity {
                    Some(reason) => {
                        MountOutcome::RefusedFor(RefusalReason::PackageIntegrity(reason), message)
                    }
                    None => MountOutcome::Refused(message),
                };
                tracing::error!("domain OS {name:?} not mounted: {outcome:?}");
                return (app, report(outcome, ResourceStatus::NotChecked));
            }
            Err(err) => {
                return (
                    app,
                    report(
                        MountOutcome::Degraded(format!("the package check panicked: {err}")),
                        ResourceStatus::NotChecked,
                    ),
                );
            }
        }
    }
    // Activation defers `supervise` until warmup or first use. Admission,
    // resources, the data directory, and the proxy route are already done.
    // `None` keeps the eager start below.
    if let Some(activation) = host.activation.clone() {
        if host.shutdown.is_cancelled() {
            return (
                app,
                report(
                    MountOutcome::Degraded(SHUTTING_DOWN.to_owned()),
                    ResourceStatus::NotChecked,
                ),
            );
        }
        let memory = memory_lend.as_ref().map(|(_, partition, _, lease)| {
            crate::component_activation::MemoryMark {
                partition: partition.clone(),
                kv: lease.kv.clone(),
            }
        });
        activation.register(crate::component_activation::StartPlan {
            name: name.clone(),
            spec,
            callback_dir: host.callback_dir.clone(),
            current: current.clone(),
            methods: methods_for,
            offer,
            timings: host.timings,
            package_check,
            shutdown: host.shutdown.clone(),
            supervisors: host.supervisors.clone(),
            memory,
        });
        #[cfg(test)]
        note_before_route_publish(&name);
        if host.shutdown.is_cancelled() {
            return (
                app,
                report(
                    MountOutcome::Degraded(SHUTTING_DOWN.to_owned()),
                    ResourceStatus::NotChecked,
                ),
            );
        }
        tracing::info!(
            "domain OS {name:?} routed at {namespace}; process starts on warmup or first use (grants: {granted_names:?})"
        );
        let app = if prebound {
            app
        } else {
            agent24_os_proto::proxy::mount(app, &namespace, current)
        };
        let mut mounted = report(MountOutcome::Mounted, resources);
        mounted.granted = granted_names;
        return (app, mounted);
    }
    // Started and registered in one step, unless the shutdown has closed the
    // list — which it may have while the directory was being prepared.
    let started = host.supervisors.start_with(|| {
        agent24_os_proto::supervisor::supervise(
            spec,
            host.callback_dir.clone(),
            current.clone(),
            methods_for,
            offer,
            host.timings,
            package_check,
            host.shutdown.clone(),
        )
        .map(|handle| Supervised {
            name: name.clone(),
            handle,
            current: current.clone(),
        })
    });
    match started {
        None => return degraded(app, SHUTTING_DOWN.to_owned()),
        // A fresh slot, held by nobody: not expected. Still not a mounted module.
        Some(Err(held)) => return degraded(app, held.to_string()),
        Some(Ok(())) => {}
    }
    // T8.5c-W-mount decision 5 (H1): only now — supervisor slot occupied,
    // child task spawned — is this partition really "mounted" in the sense
    // that lets the durable catalog advance `last_seen_at`. The two failure
    // branches above `return` before reaching here (verified by reading the
    // `match` above, twice, independently — this is the exact H1 regression
    // this decision exists to prevent), so a `lend()` that succeeded but
    // whose module then failed to start leaves the durable identity row
    // recorded (from `ensure_recorded`) but NOT marked active.
    //
    // Known gap, honestly recorded rather than silently skipped: there is
    // no end-to-end test that forces `Some(Err(held))` specifically (a real
    // supervisor-slot conflict) — `mount_all`'s own `claimed.insert(name)`
    // check already makes it unreachable in ordinary sequential mounting,
    // and provoking it would need an injectable seam into
    // `agent24_os_proto::supervisor::supervise` that does not exist today.
    // `an_oop_module_whose_partition_cannot_be_recorded_mounts_without_memory`
    // (this module's tests) covers the other, reachable failure —
    // `ensure_recorded` itself failing — end to end; the catalog-level
    // `mark_mounted`/`ensure_recorded` split (`os_memory::tests`) covers the
    // durable-state half of this exact scenario directly.
    if let Some((_, partition, _, lease)) = memory_lend {
        partitions
            .mark_mounted(partition, &lease.kv, &agent24_memory::SystemClock)
            .await;
    }
    // `mark_mounted` awaits. A cancel in that gap has already registered the
    // supervisor; do not publish the namespace over it. The supervisor stays
    // in the list for the shutdown to stop. The report matches the token
    // check before `prepare_dir`: no route.
    #[cfg(test)]
    note_before_route_publish(&name);
    if host.shutdown.is_cancelled() {
        return (
            app,
            report(
                MountOutcome::Degraded(SHUTTING_DOWN.to_owned()),
                ResourceStatus::NotChecked,
            ),
        );
    }
    tracing::info!(
        "domain OS {name:?} started from {} and proxied at {namespace} (grants: {granted_names:?})",
        package.dir.display()
    );
    let app = if prebound {
        app
    } else {
        agent24_os_proto::proxy::mount(app, &namespace, current)
    };
    // Only THIS branch — a module actually started — carries `granted_names`;
    // `report`'s own default (used by `refused`/`degraded` above) stays
    // `Vec::new()` (Codex round 2 High 2). The D9 list is the manifest's, on
    // every outcome.
    let mut mounted = report(MountOutcome::Mounted, resources);
    mounted.granted = granted_names;
    (app, mounted)
}

/// Whether an attached module holds `name` in the identity directory.
fn held_by_attached(identity: &IdentityDirectory, name: &str) -> bool {
    identity
        .claimed(name)
        .is_some_and(|claim| claim.origin.kind() == OriginKind::Attach)
}

/// The capability ids a module's D9 record declares.
fn d9_provide_ids(d9: &Option<crate::component_manifest::OsD9>) -> Vec<String> {
    d9.iter()
        .flat_map(|d9| d9.provides.iter().map(|p| p.id.clone()))
        .collect()
}

/// One package installed after startup. The checks are the package half of
/// [`mount_all_with_refusals`]: name, reserved segment, attached-module clash,
/// capability ids, consent narrowing, then [`mount_package`] on `current`.
///
/// `current` is the proxy nested at startup. This does not nest a second one.
/// When the host has an activation, the package is registered cold; the caller
/// starts it with `ensure` and only then publishes the namespace. The plan
/// holds the host's shutdown token and supervisor list by clone, not the host.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn admit_late_package(
    package: &Package,
    root: &Path,
    events: &crate::events::EventsHub,
    inventory: &dyn ModelInventory,
    memory: Option<&MemoryLease>,
    host: &ProcessHost,
    approval_broker: &Arc<crate::module_approval_broker::ModuleApprovalBroker>,
    deps: &CallbackDeps,
    kernel_consent: Option<&agent24_store::Store>,
    current: Arc<agent24_os_proto::drain::Current>,
    prior: &[MountReport],
    identity: &IdentityDirectory,
) -> MountReport {
    let name = package.manifest.name().to_owned();
    let version = package.manifest.version().to_owned();
    let namespace = package.manifest.route_namespace().to_owned();
    let snapshot = crate::component_manifest::OsD9::from_package(package);
    let d9 = snapshot.as_ref().ok().cloned();
    let report = |outcome: MountOutcome| MountReport {
        name: name.clone(),
        namespace: namespace.clone(),
        version: version.clone(),
        enabled_at_start: Some(true),
        outcome,
        granted: Vec::new(),
        resources: ResourceStatus::NotChecked,
        d9: d9.clone(),
    };
    if let Err(why) = snapshot {
        return report(MountOutcome::Refused(why));
    }
    if version.trim().is_empty() || !agent24_domain::is_valid_module_name(&name) {
        return report(MountOutcome::Refused(
            "the package name or version cannot be routed".to_owned(),
        ));
    }
    let origin = package_origin(&package.dir);
    if identity.origin_conflict(&name, &origin).is_some() {
        return report(MountOutcome::RefusedFor(
            RefusalReason::ReservedComponentName,
            format!("the package name {name:?} is reserved for another module"),
        ));
    }
    if is_reserved_kernel_segment(&name) {
        return report(MountOutcome::Refused(format!(
            "the name {name:?} is a kernel route segment"
        )));
    }
    if held_by_attached(identity, &name) {
        return report(MountOutcome::Refused(
            "registered as an attached module".to_owned(),
        ));
    }
    if let Some(d9) = &d9
        && let Some((reason, why)) = capability_refusal(identity, d9, prior)
    {
        return report(MountOutcome::RefusedFor(reason, why));
    }
    if let Err(conflict) = identity.claim(&name, origin, &d9_provide_ids(&d9)) {
        return report(MountOutcome::Refused(format!(
            "the identity directory refuses {name:?}: {conflict:?}"
        )));
    }
    let kernel_names: Vec<String> = package
        .manifest
        .kernel_capabilities()
        .iter()
        .map(|cap| cap.as_str().to_owned())
        .collect();
    let operations = crate::component_routes::kernel_consent_operations(&name);
    let narrowed = crate::kernel_consent::narrow_for_mount(
        kernel_consent,
        crate::kernel_consent::classify(package),
        &name,
        package.signing_team.as_deref(),
        &kernel_names,
        &operations,
    )
    .await;
    let host_ref = std::result::Result::<&ProcessHost, &str>::Ok(host);
    mount_package(
        Router::new(),
        package,
        MountTarget {
            name,
            namespace,
            version,
            enabled_at_start: Some(true),
            d9,
        },
        root,
        events,
        inventory,
        memory,
        &mut crate::os_memory::OsMemoryCatalog::default(),
        host_ref,
        approval_broker,
        deps,
        narrowed,
        Some(current),
    )
    .await
    .1
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::capabilities::requires::KERNEL_OOP_GRANTS;
    use agent24_attach::attached::RESERVED_KERNEL_SEGMENTS;
    use agent24_domain::{DomainOsManifest, ModelAccess, Result as DomainResult};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    /// Defaults for the ME-2 knobs, so the mount tests keep testing MOUNTING.
    /// The registry and resource cases have their own tests below.
    fn all_enabled() -> crate::os_config::OsConfig {
        crate::os_config::OsConfig::default()
    }

    /// T7b/ME-3e: a throwaway broker for tests that don't care about approval
    /// behavior — built on the SAME hub the test passes as `mount_all`'s
    /// `events`, so a test that DOES look at broadcast events sees module
    /// approval ones on the same receiver.
    async fn test_approval_broker(
        hub: &crate::events::EventsHub,
    ) -> Arc<crate::module_approval_broker::ModuleApprovalBroker> {
        crate::module_approval_broker::ModuleApprovalBroker::new(
            agent24_store::Store::open_memory().await.unwrap(),
            hub.clone(),
        )
    }

    /// ME4-1.4.1: a throwaway `RunTrigger` for [`test_callback_deps`] — its
    /// `Scheduler` handle only needs to exist and be minimally usable for
    /// these `mount_all`/`mount_package` tests (none of which drive the tick
    /// loop or a real fire), so every fire is answered the same way
    /// `KernelTrigger` (`server.rs`) answers a module row before ME4-1.3.1
    /// wires a real deliverer: `Deferred(MountPending)`.
    struct NoopTrigger;

    #[async_trait::async_trait]
    impl agent24_scheduler::RunTrigger for NoopTrigger {
        async fn trigger(
            &self,
            _invocation: &agent24_scheduler::ScheduleInvocation,
        ) -> agent24_scheduler::FireOutcome {
            agent24_scheduler::FireOutcome::Deferred {
                reason: agent24_scheduler::DeferReason::MountPending,
            }
        }
    }

    /// A throwaway [`CallbackDeps`] for tests that don't care about the
    /// scheduler handle's own behaviour — a fresh in-memory store, so it
    /// shares nothing with whatever the test's own `hub`/store are. `models`
    /// is `None`: these tests don't exercise model routing (a real `serve()`
    /// always builds one — see [`test_callback_deps_with_models`] for the
    /// tests that do care).
    async fn test_callback_deps() -> CallbackDeps {
        let store = agent24_store::Store::open_memory().await.unwrap();
        CallbackDeps {
            scheduler: agent24_scheduler::Scheduler::new(
                store,
                Arc::new(NoopTrigger),
                Arc::new(|_body: EventBody| {}),
            ),
            models: None,
            assistant: None,
            net_audit: None,
        }
    }

    /// Same as [`test_callback_deps`], but with a real (routerless)
    /// `ModelCallbackDeps` — for J2/J10 tests that need `granted.has(Models)`
    /// to actually produce a grant.
    async fn test_callback_deps_with_models() -> CallbackDeps {
        let mut deps = test_callback_deps().await;
        deps.models = Some(crate::model_callback::ModelCallbackDeps {
            router: Arc::new(agent24_models::router::ModelRouter::with_defaults(vec![])),
            usage: Arc::new(crate::model_callback::MemoryUsageSink::default()),
            cancel_root: tokio_util::sync::CancellationToken::new(),
            admission: crate::model_callback::ModelAdmission::new(
                crate::model_callback::MODEL_MAX_IN_FLIGHT_GLOBAL,
                crate::model_callback::MODEL_MAX_IN_FLIGHT_PER_MODULE,
            ),
            events: crate::events::EventsHub::default(),
            timings: std::sync::Arc::new(crate::timing_recorder::MemoryTimingSink::default()),
        });
        deps
    }

    /// A model catalogue under the test's control.
    struct TestModels(std::result::Result<Vec<String>, String>);
    impl ModelInventory for TestModels {
        fn available(&self) -> std::result::Result<&[String], String> {
            match &self.0 {
                Ok(v) => Ok(v),
                Err(e) => Err(e.clone()),
            }
        }
    }
    fn no_models() -> TestModels {
        TestModels(Ok(Vec::new()))
    }

    /// A catalogue entry that hands back an already-built fake. Construction is
    /// what the mounter now controls, so tests that are about MOUNTING supply a
    /// builder that always succeeds; the construction-failure cases build their own.
    fn entry<M: DomainModule + 'static>(m: Arc<M>) -> Installed {
        let name = m.manifest().name().to_owned();
        let version = m.manifest().version().to_owned();
        Installed {
            name,
            version,
            build: Build::InProcess(Box::new(move || Ok(m.clone() as Arc<dyn DomainModule>))),
        }
    }

    /// A catalogue entry whose builder FAILS — the case that used to vanish from
    /// the reports entirely.
    fn broken_entry(name: &str, why: &str) -> Installed {
        let why = why.to_owned();
        Installed {
            name: name.to_owned(),
            version: "0.0.0".to_owned(),
            build: Build::InProcess(Box::new(move || Err(why.clone()))),
        }
    }

    /// `mount_all` with the ME-2 knobs defaulted.
    pub(crate) async fn mount(
        catalogue: &[Installed],
        root: &Path,
        hub: &crate::events::EventsHub,
    ) -> (Router, Vec<MountReport>) {
        let (app, reports, _) = mount_all(
            catalogue,
            root,
            hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(hub).await,
            test_callback_deps().await,
        )
        .await;
        (app, reports)
    }

    fn manifest_yaml(name: &str, kind: &str) -> String {
        // ME-3b-3: an out-of-process module must declare how to start it, and an
        // in-process one must not. Both halves are refused at parse time, so the
        // fixture cannot simply always include a spawn block.
        let spawn = if kind == "out_of_process_provider" {
            "spawn:\n  command: bin/mod\n"
        } else {
            ""
        };
        format!(
            "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             kernel_capabilities: [events]\nimpl_kind: {kind}\n{spawn}"
        )
    }

    /// A stand-in domain OS, deliberately NOT Sin90: if these tests used the real
    /// module, a mounter that special-cased Sin90 would pass them all. Using a name
    /// the production code has never seen turns "the mounter has no module-specific
    /// branch" into something a test can regress on — evidence, not proof.
    struct FakeModule {
        manifest: DomainOsManifest,
        fail_open: bool,
        opened_in: std::sync::Mutex<Option<std::path::PathBuf>>,
        /// The context the mounter handed over, so a test can check WHAT was lent
        /// rather than only that mounting succeeded.
        ctx: std::sync::Mutex<Option<Arc<dyn KernelCtx>>>,
        /// Whether the mounter ever ASKED this module for routes. A module that
        /// failed to open must never be asked — otherwise "the kernel serves the
        /// 503" would be indistinguishable from "the module's routes happen not to
        /// be reachable".
        routes_built: std::sync::atomic::AtomicUsize,
    }

    impl FakeModule {
        fn new(name: &str) -> Arc<Self> {
            Self::with(name, "in_process_crate", false)
        }
        fn with(name: &str, kind: &str, fail_open: bool) -> Arc<Self> {
            Self::from_yaml(&manifest_yaml(name, kind), fail_open)
        }
        fn from_yaml(yaml: &str, fail_open: bool) -> Arc<Self> {
            Arc::new(Self {
                manifest: DomainOsManifest::from_yaml(yaml).unwrap(),
                fail_open,
                opened_in: std::sync::Mutex::new(None),
                ctx: std::sync::Mutex::new(None),
                routes_built: std::sync::atomic::AtomicUsize::new(0),
            })
        }
        fn routes_built(&self) -> usize {
            self.routes_built.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn opened(&self) -> Option<std::path::PathBuf> {
            self.opened_in.lock().unwrap().clone()
        }
        fn ctx(&self) -> Option<Arc<dyn KernelCtx>> {
            self.ctx.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl DomainModule for FakeModule {
        fn manifest(&self) -> &DomainOsManifest {
            &self.manifest
        }
        async fn open_store(&self, dir: &Path) -> DomainResult<()> {
            *self.opened_in.lock().unwrap() = Some(dir.to_path_buf());
            if self.fail_open {
                return Err(agent24_domain::DomainError::Store("boom".into()));
            }
            Ok(())
        }
        fn routes(&self, ctx: Arc<dyn KernelCtx>) -> Router {
            self.routes_built
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *self.ctx.lock().unwrap() = Some(ctx.clone());
            let name = self.manifest.name().to_owned();
            Router::new().route(
                "/ping",
                axum::routing::get(move || {
                    let has_events = ctx.events().is_some();
                    let module = ctx.events().map(|s| s.module().to_owned());
                    // Emit through the sink so the test can observe attribution.
                    if let Some(sink) = ctx.events() {
                        let _ = sink.emit("ping.served", serde_json::Map::new());
                    }
                    async move {
                        axum::Json(serde_json::json!({
                            "name": name, "events": has_events, "sink_module": module
                        }))
                    }
                }),
            )
        }
    }

    async fn body_json(r: axum::response::Response) -> serde_json::Value {
        let b = axum::body::to_bytes(r.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&b).unwrap()
    }

    async fn get(app: &Router, uri: &str) -> axum::response::Response {
        app.clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_module_mounts_under_the_namespace_its_manifest_derives() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("zzquux");
        let (app, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;

        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert_eq!(reports[0].namespace, "/api/v1/zzquux");

        // Nested under the namespace the MANIFEST derives, not one the kernel spells.
        let r = get(&app, "/api/v1/zzquux/ping").await;
        assert_eq!(r.status(), StatusCode::OK);
        let j = body_json(r).await;
        assert_eq!(j["name"], "zzquux");
        // The store was opened in the name-derived directory.
        assert_eq!(m.opened().unwrap(), tmp.path().join("zzquux"));
    }

    #[tokio::test]
    async fn each_module_gets_its_own_namespace_directory_and_sink_name() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let a = FakeModule::new("aaa");
        let b = FakeModule::new("bbb");
        let (app, reports) = mount(&[entry(a.clone()), entry(b.clone())], tmp.path(), &hub).await;
        assert!(reports.iter().all(|r| r.outcome == MountOutcome::Mounted));

        assert_eq!(
            body_json(get(&app, "/api/v1/aaa/ping").await).await["sink_module"],
            "aaa"
        );
        assert_eq!(
            body_json(get(&app, "/api/v1/bbb/ping").await).await["sink_module"],
            "bbb"
        );
        assert_ne!(
            a.opened(),
            b.opened(),
            "two modules must never share a store directory"
        );
        // An unknown path inside a mounted namespace is a plain 404 — the module
        // supplied no fallback, so nothing swallows it. (This does NOT show that
        // one module cannot answer on the other's namespace; the distinct
        // `sink_module` values above are what show they stayed separate.)
        assert_eq!(
            get(&app, "/api/v1/aaa/nope").await.status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn a_duplicate_name_is_refused_without_touching_its_store() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let first = FakeModule::new("dup");
        let second = FakeModule::new("dup");
        let (app, reports) = mount(
            &[entry(first.clone()), entry(second.clone())],
            tmp.path(),
            &hub,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert!(matches!(reports[1].outcome, MountOutcome::Refused(_)));
        // Reserved BEFORE anything module-side runs: the loser was never asked to
        // open a store OR to build routes. (It cannot prove no mkdir happened —
        // the WINNER creates that same directory — which is why the assertion is
        // about the module's own entry points, not the filesystem.)
        assert!(
            second.opened().is_none(),
            "a refused module must not have opened a store"
        );
        assert_eq!(
            second.routes_built(),
            0,
            "a refused module must never be asked for routes"
        );
        // The namespace still serves the FIRST module.
        assert_eq!(get(&app, "/api/v1/dup/ping").await.status(), StatusCode::OK);
    }

    // ── SUP-4: packages on disk, started under a supervisor ──────────────

    /// A package module in Python: it serves HTTP on the listener the kernel
    /// hands it (fd `A24_LISTEN_FD`), computes its manifest digest the way
    /// SPEC §3 says — `sha256:` + hex of the manifest file's bytes — reports it
    /// in `initialize`, and exits when its callback connection ends (D1).
    const PACKAGE_MODULE: &str = r#"import hashlib, json, os, socket, threading
name = os.environ["A24_MODULE_NAME"]
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = conn.recv(4096)
            if not chunk:
                break
            head += chunk
        body = ("hello from " + name).encode()
        conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
f.readline()
while f.readline():
    pass
"#;

    /// T7a/ME-3e (judgement 10): a package module that, after handshaking,
    /// reads back whether its `initialize` result's `offer` covers
    /// `_a24/events/`, then makes ONE real `_a24/events/emit` call over the
    /// callback socket and records the raw JSON-RPC response — so the Rust
    /// test can assert on the real wire behaviour rather than a Rust-side
    /// simulation of it. No HTTP listener is served; this probe is only
    /// about the callback channel.
    const EVENTS_PROBE_MODULE: &str = r#"import hashlib, json, os, socket, threading
name = os.environ["A24_MODULE_NAME"]
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
init_resp = json.loads(f.readline())
provides = init_resp.get("result", {}).get("offer", {}).get("provides", [])
offers_events = any("_a24/events/emit".startswith(p) for p in provides)
emit_req = {"jsonrpc": "2.0", "id": "2", "method": "_a24/events/emit",
            "params": {"kind": "task.transitioned", "payload": {"x": 1}}}
cb.sendall((json.dumps(emit_req) + "\n").encode())
emit_resp = json.loads(f.readline())
# Write-to-temp + rename is atomic on the same filesystem (POSIX rename(2)):
# a plain `open(..., "w")` truncates the file before any bytes are written
# (and the buffered writer may not flush until `close()`), so a concurrent
# reader can observe an empty or partial file — this is what let
# `granted_and_offer_and_the_real_call_agree_for_both_outcomes` fail with
# "EOF while parsing a value" under load (FU-78). This way any concurrent
# reader sees either the old (absent) file or the new complete one, never
# a half-written one. See `me3f_blackbox.rs`'s `dump_atomic` for the same
# pattern.
with open("probe.json.tmp", "w") as out:
    json.dump({"offers_events": offers_events, "emit_response": emit_resp}, out)
os.replace("probe.json.tmp", "probe.json")
while f.readline():
    pass
"#;

    /// Write a package for `name` under `packages`: a manifest whose spawn
    /// command runs [`PACKAGE_MODULE`]. The module learns its name from an
    /// argument-free environment, so it is written into the script.
    fn write_package(packages: &Path, name: &str) {
        write_package_with(packages, name, "[]", PACKAGE_MODULE);
    }

    /// Like [`write_package`], but with a caller-chosen `kernel_capabilities`
    /// YAML list and script — for T7a/ME-3e tests that need a module to
    /// declare `events` (or an unrecognised capability).
    fn write_package_with(packages: &Path, name: &str, kernel_capabilities: &str, script: &str) {
        let dir = packages.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = format!(
            "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             kernel_capabilities: {kernel_capabilities}\nimpl_kind: out_of_process_provider\n\
             spawn:\n  command: bin/launch\n"
        );
        std::fs::write(dir.join("domain-os.yml"), &yaml).unwrap();
        std::fs::write(
            dir.join("mod.py"),
            script.replace("os.environ[\"A24_MODULE_NAME\"]", &format!("{name:?}")),
        )
        .unwrap();
        // `bin/launch` is a native binary. It execs the system python on
        // `mod.py` — a test double; the product still rejects `command: python3`.
        // An unparseable manifest (an unknown capability, for example) is
        // refused at `from_yaml`, before integrity is read. `generate` uses
        // that same parser, so it cannot seal one. Leave it unsealed: the
        // refusal stays the parse error, which is what the test asserts.
        if agent24_domain::DomainOsManifest::from_yaml(&yaml).is_ok() {
            agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
        }
    }

    /// The catalogue entries `serve` would make of `packages`.
    fn discovered(packages: &Path) -> Vec<Installed> {
        agent24_os_packages::test_support::scan(
            packages,
            &tokio_util::sync::CancellationToken::new(),
        )
        .found
        .into_iter()
        .map(|d| Installed {
            name: d.manifest.name().to_owned(),
            version: d.manifest.version().to_owned(),
            build: Build::Package(Box::new(Package {
                manifest: d.manifest,
                dir: d.dir,
                digest: d.digest,
                signing_team: None,
                market: None,
                first_party: Default::default(),
                dev: false,
            })),
        })
        .collect()
    }

    #[tokio::test]
    async fn failed_package_mount_skips_skill_scan() {
        let state = crate::server::tests::state().await;
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        crate::skill_routes::module_skills::write_skill(
            &packages.join("remote"),
            "pkg-note",
            "hello",
        );
        write_package(&packages, "remote");
        let (_, reports, _) = mount_all_with_refusals(
            &discovered(&packages),
            &tmp.path().join("os"),
            &state.events,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Err("no process host"),
            &state.module_approval_broker,
            &[],
            &crate::component_manifest::identity_directory(),
            test_callback_deps().await,
            Some(&state.store),
        )
        .await;
        assert!(matches!(reports[0].outcome, MountOutcome::Degraded(_)));
        assert!(state.store.list_skill_revisions().await.unwrap().is_empty());
    }

    pub(crate) async fn mount_skill_packages(
        state: &mut crate::server::AppState,
        root: &Path,
        names: &[&str],
    ) {
        let packages = root.join("packages");
        for name in names {
            write_package(&packages, name);
        }
        let mut host = test_host(root);
        host.activation = Some(crate::component_activation::ComponentActivation::new(
            host.shutdown.clone(),
        ));
        let (_, reports, _) = mount_all_with_refusals(
            &discovered(&packages),
            &root.join("os"),
            &state.events,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &state.module_approval_broker,
            &[],
            &crate::component_manifest::identity_directory(),
            test_callback_deps().await,
            Some(&state.store),
        )
        .await;
        assert_eq!(reports.len(), names.len());
        for report in &reports {
            assert_eq!(report.outcome, MountOutcome::Mounted);
        }
        state.os_reports = Arc::new(reports);
        state.activation = host.activation;
        state.supervisors = Some(host.supervisors);
    }

    /// A process host for tests: a callback directory under a short path, and
    /// a shell trampoline that execs the module (the daemon binary is the
    /// real one, and is not available to a unit test).
    fn test_host(tmp: &Path) -> ProcessHost {
        use std::os::unix::fs::PermissionsExt;
        let trampoline = tmp.join("trampoline.sh");
        std::fs::write(
            &trampoline,
            "#!/bin/sh\nwhile [ \"$1\" != \"--a24-exec-module\" ]; do shift; done\nshift\nexec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&trampoline, std::fs::Permissions::from_mode(0o755)).unwrap();
        ProcessHost {
            signature: agent24_os_packages::test_support::signature_policy(),
            callback_dir: Arc::new(agent24_os_proto::endpoint::CallbackDir::create(tmp).unwrap()),
            trampoline: agent24_os_proto::launch::Trampoline {
                program: trampoline,
                args: Vec::new(),
            },
            timings: agent24_os_proto::supervisor::Timings {
                stop_grace: std::time::Duration::from_secs(1),
                ..agent24_os_proto::supervisor::Timings::default()
            },
            supervisors: Arc::new(Supervisors::default()),
            shutdown: tokio_util::sync::CancellationToken::new(),
            activation: None,
            _fallback_dir: None,
        }
    }

    /// SUP-4, the real path: a package found on disk is started under a
    /// supervisor, completes its handshake — with the digest of its own
    /// manifest — and answers through the kernel's proxy at its namespace; its
    /// data directory is prepared; and it stops cleanly. (The successor of the
    /// old tripwire: out-of-process modules now mount. The CLI's "applies at
    /// the next daemon start" still holds — a toggle still acts only at start.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_package_is_started_and_proxied() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "remote");
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "{:?}",
            reports[0]
        );
        assert!(
            root.join("remote").is_dir(),
            "its data directory was not prepared"
        );
        assert_eq!(
            host.supervisors.lock().running.as_ref().map(Vec::len),
            Some(1)
        );

        // `module_not_ready` until the handshake, then the module's own answer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let body = loop {
            let res = get(&app, "/api/v1/remote/hi").await;
            if res.status() == StatusCode::OK {
                let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
                break String::from_utf8_lossy(&bytes).into_owned();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the module never became ready"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(body, "hello from remote");

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// The office pipe a mounted package's sandbox gets is the verified
    /// host grant, not the directory name: a package in the reserved
    /// directory with the compiled-in catalog, whose program is not the one
    /// this app ships (a unit test runs from no app bundle at all), is started
    /// without it. Observed in the sandbox profile its launcher is handed;
    /// only macOS builds one (Seatbelt), so only macOS runs this.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unverified_package_in_the_reserved_directory_gets_no_office_pipe() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let id = "documents";
        let script = format!(
            "import os\nopen(os.environ['A24_DATA_DIR'] + '/profile', 'w').write(os.environ.get('A24_SEATBELT_PROFILE', 'unset'))\n{PACKAGE_MODULE}"
        );
        write_package_with(&packages, id, "[]", &script);
        append_provides(&packages, id, &[id]);
        assert!(
            !crate::component_routes::compiled_host_grants(id, &packages.join(id))
                .unwrap()
                .sandbox
                .write_rules
                .is_empty(),
            "the directory and catalog alone would open the pipe"
        );
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (_app, reports, _) = mount_all(
            &discovered(&packages),
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "{:?}",
            reports[0]
        );
        let written = root.join(id).join("profile");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let profile = loop {
            if let Ok(text) = std::fs::read_to_string(&written)
                && !text.is_empty()
            {
                break text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the module never started"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert!(profile.contains("(version 1)"), "{profile}");
        assert!(!profile.contains("OSL_PIPE"), "{profile}");
        assert!(!profile.contains("/usr/bin/sw_vers"), "{profile}");
        assert_eq!(profile.matches("(global-name ").count(), 4);
        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// Once the daemon's shutdown has begun — a SIGTERM during startup — no
    /// further package is started: each reports why, and nothing is left for
    /// the shutdown to stop (review of SUP-4, round 2).
    #[tokio::test]
    async fn no_package_is_started_once_shutdown_has_begun() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "remote");
        let host = test_host(tmp.path());
        assert!(host.supervisors.close().is_empty());
        let hub = crate::events::EventsHub::default();
        let (_, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("shutting down"), "{why}"),
            other => panic!("expected Degraded, got {other:?}"),
        }
        assert!(
            host.supervisors.close().is_empty(),
            "a package was started during the shutdown"
        );
    }

    /// `prepare_dir` has returned and the earlier cancel check has already
    /// passed. Cancelling in that hook must not register a supervisor or
    /// publish the namespace.
    #[tokio::test]
    async fn a_cancel_after_prepare_dir_registers_nothing_and_publishes_nothing() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "afterprep");
        let host = test_host(tmp.path());
        let shutdown = host.shutdown.clone();
        *super::AFTER_PREPARE_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(std::sync::Arc::new(move |dir| {
                if dir.ends_with("afterprep") {
                    shutdown.cancel();
                }
            }));
        let _clear = ClearPrepareDir;
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("shutting down"), "{why}"),
            other => panic!("mounted after prepare_dir: {other:?}"),
        }
        assert_eq!(reports[0].resources, ResourceStatus::NotChecked);
        assert!(
            root.join("afterprep").is_dir(),
            "prepare_dir did not finish before the cancel"
        );
        assert!(
            host.supervisors.statuses().is_empty(),
            "a supervisor was registered"
        );
        assert_eq!(
            get(&app, "/api/v1/afterprep/hi").await.status(),
            StatusCode::NOT_FOUND,
            "the package route was published"
        );
        assert!(host.supervisors.close().is_empty());
    }

    /// The supervisor is already in the list. Cancelling before the route is
    /// published must leave the namespace unpublished. The supervisor stays
    /// registered; the shutdown still stops it.
    #[tokio::test]
    async fn a_cancel_after_registration_does_not_publish_the_route() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "afterreg");
        let host = test_host(tmp.path());
        let shutdown = host.shutdown.clone();
        *super::BEFORE_ROUTE_PUBLISH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(std::sync::Arc::new(move |name| {
                if name == "afterreg" {
                    shutdown.cancel();
                }
            }));
        let _clear = ClearRoutePublish;
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("shutting down"), "{why}"),
            other => panic!("route published after registration: {other:?}"),
        }
        assert_eq!(reports[0].resources, ResourceStatus::NotChecked);
        assert_eq!(
            host.supervisors.statuses().len(),
            1,
            "the supervisor was not registered, so this did not reach the publish check"
        );
        assert_eq!(
            get(&app, "/api/v1/afterreg/hi").await.status(),
            StatusCode::NOT_FOUND,
            "the package route was published"
        );
        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    struct ClearPrepareDir;

    impl Drop for ClearPrepareDir {
        fn drop(&mut self) {
            *super::AFTER_PREPARE_DIR
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    struct ClearRoutePublish;

    impl Drop for ClearRoutePublish {
        fn drop(&mut self) {
            *super::BEFORE_ROUTE_PUBLISH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    // ── T7a/ME-3e: out-of-process capability grants + `_a24/events/emit` ──

    /// Judgement 9: `Capability::parse` already rejects an unrecognised
    /// capability name at manifest-parse time — confirmed here at the NEW
    /// consumption point (an out-of-process package's manifest), not because
    /// the behaviour is new, but because `mount_package` never used to read
    /// `kernel_capabilities` at all, so nothing had exercised this combination
    /// before. There is no "partially granted" outcome: the whole module is
    /// refused before it ever reaches the catalogue.
    #[test]
    fn a_package_declaring_an_unknown_capability_never_reaches_the_catalogue() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        write_package_with(&packages, "typo", "[events, telepthy]", PACKAGE_MODULE);
        let scan = agent24_os_packages::test_support::scan(
            &packages,
            &tokio_util::sync::CancellationToken::new(),
        );
        assert!(
            scan.found.is_empty(),
            "a manifest with an unknown capability must not be mountable"
        );
        assert_eq!(scan.refused.len(), 1);
        assert!(
            scan.refused[0].why.contains("telepthy"),
            "{}",
            scan.refused[0].why
        );
    }

    /// T7b/ME-3e (judgement 17): like [`EVENTS_PROBE_MODULE`], but for
    /// `_a24/approval/status` — a QUERY method that needs no live
    /// `request_id`/`approval_token` pair (unlike `gate`/`advise`, which are
    /// tied to a proxied HTTP request this probe never makes; see the design
    /// doc "现状" 2 on why `status` is independent of that machinery). Good
    /// enough to prove offer/grant/real-call agree on `approval` without
    /// building a probe that also serves HTTP.
    const APPROVAL_PROBE_MODULE: &str = r#"import hashlib, json, os, socket, threading
name = os.environ["A24_MODULE_NAME"]
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
init_resp = json.loads(f.readline())
provides = init_resp.get("result", {}).get("offer", {}).get("provides", [])
offers_approval = any("_a24/approval/status".startswith(p) for p in provides)
status_req = {"jsonrpc": "2.0", "id": "2", "method": "_a24/approval/status",
              "params": {"approval_id": "does-not-exist"}}
cb.sendall((json.dumps(status_req) + "\n").encode())
status_resp = json.loads(f.readline())
# Write-to-temp + rename is atomic on the same filesystem (POSIX rename(2)):
# a plain `open(..., "w")` truncates the file before any bytes are written
# (and the buffered writer may not flush until `close()`), so a concurrent
# reader can observe an empty or partial file — this is what let this test
# fail with "EOF while parsing a value" under load (FU-78). This way any
# concurrent reader sees either the old (absent) file or the new complete
# one, never a half-written one. See `me3f_blackbox.rs`'s `dump_atomic` for
# the same pattern.
with open("probe.json.tmp", "w") as out:
    json.dump({"offers_approval": offers_approval, "status_response": status_resp}, out)
os.replace("probe.json.tmp", "probe.json")
while f.readline():
    pass
"#;

    /// T7b/ME-3e (judgement 17): the additive `Offer` rule specifically — a
    /// module granted ONLY `approval` (not `events`) must still see
    /// `_a24/approval/` in its offer. An if/else between the two prefixes
    /// (what T7a shipped) could never produce this: it would pick one
    /// prefix or the other, never both independently.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approval_only_grant_still_offers_the_approval_prefix_and_the_real_call_agrees() {
        for (name, capabilities, expect_granted) in
            [("granted", "[approval]", true), ("ungranted", "[]", false)]
        {
            let tmp = tempfile::Builder::new()
                .prefix("a24")
                .tempdir_in("/tmp")
                .unwrap();
            let packages = tmp.path().join("packages");
            write_package_with(&packages, name, capabilities, APPROVAL_PROBE_MODULE);
            let host = test_host(tmp.path());
            let hub = crate::events::EventsHub::default();
            let (_, reports, _) = mount_all(
                &discovered(&packages),
                &tmp.path().join("os"),
                &hub,
                Ok(&all_enabled()),
                &no_models(),
                None,
                Ok(&host),
                &test_approval_broker(&hub).await,
                test_callback_deps().await,
            )
            .await;
            assert_eq!(
                reports[0].outcome,
                MountOutcome::Mounted,
                "{:?}",
                reports[0]
            );
            assert_eq!(
                reports[0].granted,
                if expect_granted {
                    vec!["approval".to_owned()]
                } else {
                    Vec::new()
                },
                "MountReport.granted for {name:?} — not `events`, proving Offer is additive \
                 by capability, not by an if/else"
            );

            let probe_path = packages.join(name).join("probe.json");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let probe: serde_json::Value = loop {
                if let Ok(bytes) = std::fs::read(&probe_path) {
                    break serde_json::from_slice(&bytes).unwrap();
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the module never wrote its probe"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            };

            assert_eq!(
                probe["offers_approval"].as_bool(),
                Some(expect_granted),
                "the real handshake's offer for {name:?} must include `_a24/approval/` \
                 with NO `events` grant at all"
            );
            let status_response = &probe["status_response"];
            if expect_granted {
                assert_eq!(
                    status_response["error"]["data"]["kind"].as_str(),
                    Some("not_found"),
                    "a granted module's real status call on an unknown id: {status_response}"
                );
            } else {
                assert_eq!(
                    status_response["error"]["data"]["kind"].as_str(),
                    Some("forbidden"),
                    "an ungranted module's real call: {status_response}"
                );
            }

            for s in host.supervisors.close().running {
                s.handle.stop().await.expect("a clean stop");
            }
        }
    }

    /// Judgement 10, the three-way consistency check, over a REAL package
    /// process and a REAL `initialize` handshake (not a Rust-side simulation
    /// of the wire): a module granted `events` gets `MountReport.granted ==
    /// ["events"]`, its handshake's `offer.provides("_a24/events/emit")` is
    /// true, and a real `_a24/events/emit` call over its callback socket
    /// succeeds with `{}`. A module granted nothing gets the negative of all
    /// three: `granted == []`, no offer, and the same call comes back
    /// `forbidden` — proving the method exists (it is NOT `-32601`) but this
    /// module cannot use it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn granted_and_offer_and_the_real_call_agree_for_both_outcomes() {
        for (name, capabilities, expect_granted) in
            [("granted", "[events]", true), ("ungranted", "[]", false)]
        {
            let tmp = tempfile::Builder::new()
                .prefix("a24")
                .tempdir_in("/tmp")
                .unwrap();
            let packages = tmp.path().join("packages");
            write_package_with(&packages, name, capabilities, EVENTS_PROBE_MODULE);
            let host = test_host(tmp.path());
            let hub = crate::events::EventsHub::default();
            let mut events = hub.subscribe();
            let (_, reports, _) = mount_all(
                &discovered(&packages),
                &tmp.path().join("os"),
                &hub,
                Ok(&all_enabled()),
                &no_models(),
                None,
                Ok(&host),
                &test_approval_broker(&hub).await,
                test_callback_deps().await,
            )
            .await;
            assert_eq!(
                reports[0].outcome,
                MountOutcome::Mounted,
                "{:?}",
                reports[0]
            );
            assert_eq!(
                reports[0].granted,
                if expect_granted {
                    vec!["events".to_owned()]
                } else {
                    Vec::new()
                },
                "MountReport.granted for {name:?}"
            );

            let probe_path = packages.join(name).join("probe.json");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let probe: serde_json::Value = loop {
                if let Ok(bytes) = std::fs::read(&probe_path) {
                    break serde_json::from_slice(&bytes).unwrap();
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the module never wrote its probe"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            };

            assert_eq!(
                probe["offers_events"].as_bool(),
                Some(expect_granted),
                "the real handshake's offer for {name:?}"
            );
            let emit_response = &probe["emit_response"];
            if expect_granted {
                assert_eq!(
                    emit_response["result"],
                    serde_json::json!({}),
                    "a granted module's real call must succeed with exactly {{}}: {emit_response}"
                );
                let (_, body) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
                        .await
                        .expect("the kernel's WS hub must see the event")
                        .unwrap();
                match body {
                    agent24_protocol::EventBody::Module(m) => {
                        assert_eq!(m.module, name);
                        assert_eq!(m.kind, "task.transitioned");
                    }
                    other => panic!("expected a module event, got {other:?}"),
                }
            } else {
                assert_eq!(
                    emit_response["error"]["data"]["kind"].as_str(),
                    Some("forbidden"),
                    "an ungranted module's real call: {emit_response}"
                );
            }

            for s in host.supervisors.close().running {
                s.handle.stop().await.expect("a clean stop");
            }
        }
    }

    /// No consent row: the package still mounts, but `granted` is empty and
    /// the handshake does not hand it the events handle.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_package_with_no_consent_record_gets_no_handle() {
        let name = "kcnorow";
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package_with(&packages, name, "[events]", EVENTS_PROBE_MODULE);
        let mut catalogue = discovered(&packages);
        match &mut catalogue[0].build {
            Build::Package(package) => package.signing_team = Some("OTHERTEAM1".into()),
            Build::InProcess(_) => panic!("expected a package"),
        }
        let store = agent24_store::Store::open_memory().await.unwrap();
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let (_, reports, _) = mount_all_with_refusals(
            &catalogue,
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            &[],
            &crate::component_manifest::identity_directory(),
            test_callback_deps().await,
            Some(&store),
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "{:?}",
            reports[0]
        );
        assert!(
            reports[0].granted.is_empty(),
            "no record must not copy the declaration into granted: {:?}",
            reports[0].granted
        );

        let probe_path = packages.join(name).join("probe.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let probe: serde_json::Value = loop {
            if let Ok(bytes) = std::fs::read(&probe_path) {
                break serde_json::from_slice(&bytes).unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the module never wrote its probe"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(probe["offers_events"].as_bool(), Some(false), "{probe}");
        assert_eq!(
            probe["emit_response"]["error"]["data"]["kind"].as_str(),
            Some("forbidden"),
            "{probe}"
        );

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// A full `AppState` with one package, `remote`, started and Running —
    /// for tests that need a real HTTP route (`stop_now_os`, `patch_os`)
    /// rather than just `Supervisors` directly. Builds on `running_package`'s
    /// same recipe but also wires `os_reports`/`module_status`/`supervisors`
    /// into the state the same way `server::run` does after its own mount
    /// pass (`server.rs`, around `state.os_reports = Arc::new(reports)`).
    pub(crate) async fn running_state(tmp: &Path) -> crate::server::AppState {
        let packages = tmp.join("packages");
        write_package(&packages, "remote");
        let host = test_host(tmp);
        let hub = crate::events::EventsHub::default();
        let (_, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        let mut status = host.supervisors.statuses().remove("remote").unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            status.wait_for(|s| *s == agent24_os_proto::supervisor::Status::Running),
        )
        .await
        .expect("the package never ran")
        .unwrap();
        let mut state = crate::server::tests::state().await;
        state.module_status = Arc::new(host.supervisors.statuses());
        state.os_reports = Arc::new(reports);
        state.supervisors = Some(host.supervisors.clone());
        state
    }

    /// Like [`write_package`], but the module crashes right after its
    /// handshake instead of serving — for FU-61's real-`recheck` test, which
    /// needs an actual restart cycle. Computes its digest from its own
    /// `domain-os.yml` (CWD is the package directory), the same way
    /// [`PACKAGE_MODULE`] does, so the very first run's handshake succeeds
    /// against whatever the daemon's `recheck`-backed check expects.
    fn write_crashing_package(packages: &Path, name: &str) {
        let dir = packages.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/launch\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("mod.py"),
            format!(
                r#"import hashlib, json, os, socket
name = {name:?}
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {{"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {{
    "protocol_versions": {{"min": 1, "max": 1000}}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
f.readline()
raise SystemExit(3)
"#
            ),
        )
        .unwrap();
        agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
    }

    /// FU-61: the REAL `discovery::recheck`-backed `PackageCheck` built at
    /// `mount()` (not a synthetic one, unlike `agent24-os-proto`'s own unit
    /// tests) genuinely stops a crash-looping module once its manifest
    /// changes during backoff — and does so without disturbing an unrelated
    /// module mounted alongside it (round-1 code-review Medium 3: the
    /// closure construction at `mount()` and the injection point in
    /// `run_loop` had never been exercised together end to end).
    #[tokio::test]
    async fn a_manifest_change_during_backoff_reports_package_changed_via_the_real_check() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_crashing_package(&packages, "crashy");
        write_package(&packages, "remote");
        // A generous backoff so the test can safely act inside the window —
        // the same style already used by `agent24-os-proto`'s own timing
        // tests for the same reason.
        let mut host = test_host(tmp.path());
        host.timings.backoff_base = std::time::Duration::from_secs(3);
        let hub = crate::events::EventsHub::default();
        let (_, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        let mut crashy_status = host.supervisors.statuses().remove("crashy").unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crashy_status.wait_for(|s| {
                matches!(
                    s,
                    agent24_os_proto::supervisor::Status::Backoff { failures: 1, .. }
                )
            }),
        )
        .await
        .expect("the module never crashed into backoff")
        .unwrap();

        // Change the manifest during the backoff window — the package
        // directory itself stays, so an unguarded restart would spawn
        // successfully and only fail much later, at the handshake.
        let crashy = packages.join("crashy");
        let yml = crashy.join("domain-os.yml");
        agent24_os_packages::test_support::make_writable(&yml).unwrap();
        std::fs::write(
            &yml,
            "name: crashy\nversion: \"0.2.0\"\nroute_namespace: /api/v1/crashy\n\
             event_module: crashy\ndata_dir: ~/.agent24/os/crashy/\n\
             kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
             spawn:\n  command: bin/launch\n",
        )
        .unwrap();
        // Same launcher and script; only the manifest version moves, so
        // recheck reports a changed digest rather than a missing seal.
        agent24_os_packages::test_support::seal(&crashy, &["bin/launch"]).unwrap();

        let status = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crashy_status.wait_for(|s| {
                matches!(
                    s,
                    agent24_os_proto::supervisor::Status::PackageChanged { .. }
                        | agent24_os_proto::supervisor::Status::Backoff { failures: 2, .. }
                )
            }),
        )
        .await
        .expect("never settled")
        .unwrap()
        .clone();
        let agent24_os_proto::supervisor::Status::PackageChanged { reason, code } = &status else {
            panic!("restarted against the replaced manifest instead of stopping: {status:?}");
        };
        assert!(reason.contains("manifest changed"), "{reason}");
        assert_eq!(
            *code,
            Some("hash_mismatch"),
            "the restart refusal must carry the typed code, not a parsed sentence: {reason}"
        );
        // The rendered hint text (naming the one recovery that actually
        // works) is pinned separately, at the unit level, by
        // `os_routes::tests::a_package_changed_module_is_told_to_restart_
        // the_daemon_not_disable_enable` — this test's job is only to prove
        // the REAL `recheck`-backed closure reaches `PackageChanged` at all.
        assert!(reports.iter().any(|r| r.name == "crashy"));

        // The unrelated module mounted alongside it is completely unaffected
        // — this test's closure never touches `os.json`, so there is
        // nothing here that COULD degrade `remote`, but the assertion is
        // cheap insurance against a future change that routes `recheck`
        // failures through shared state.
        let mut remote_status = host.supervisors.statuses().remove("remote").unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            remote_status.wait_for(|s| *s == agent24_os_proto::supervisor::Status::Running),
        )
        .await
        .expect("the unrelated module never ran")
        .unwrap();

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// The real `recheck` closure sees the daemon shutdown token. Cancelling
    /// it during backoff must not spawn again, and the reason is `cancelled`,
    /// not a hash mismatch. Wiring a fresh `CancellationToken::new()` into
    /// the closure turns this into a second `Backoff`.
    #[tokio::test]
    async fn a_cancelled_recheck_does_not_spawn_again() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_crashing_package(&packages, "crashy");
        let mut host = test_host(tmp.path());
        host.timings.backoff_base = std::time::Duration::from_secs(3);
        let shutdown = host.shutdown.clone();
        let hub = crate::events::EventsHub::default();
        let (_, _, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        let mut status = host.supervisors.statuses().remove("crashy").unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            status.wait_for(|s| {
                matches!(
                    s,
                    agent24_os_proto::supervisor::Status::Backoff { failures: 1, .. }
                )
            }),
        )
        .await
        .expect("the module never crashed into backoff")
        .unwrap();
        shutdown.cancel();

        let settled = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            status.wait_for(|s| {
                matches!(
                    s,
                    agent24_os_proto::supervisor::Status::PackageChanged { .. }
                        | agent24_os_proto::supervisor::Status::Backoff { failures: 2, .. }
                )
            }),
        )
        .await
        .expect("never settled")
        .unwrap()
        .clone();
        let agent24_os_proto::supervisor::Status::PackageChanged { reason, code } = &settled else {
            panic!("spawned again after the recheck was cancelled: {settled:?}");
        };
        assert_eq!(reason, "cancelled");
        assert!(
            code.is_none(),
            "cancel is not an integrity refusal: {code:?}"
        );
        assert!(
            !reason.contains("hash_mismatch"),
            "cancel must not look like a bad hash: {reason}"
        );

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// A package whose process appends one line to `executed` in its data
    /// directory, and which declares one tool so registration is visible.
    fn write_tooled_package(packages: &Path, name: &str) {
        let dir = packages.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/launch\n\
                 tools:\n  - operation: list-notes\n    description: lists notes\n    \
                 input_schema: {{type: object, properties: {{}}}}\n    risk: read\n    \
                 output_privacy: local_only\n    timeout_ms: 5000\n    inline_wait_ms: 1000\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("mod.py"),
            "import os\n\
             open(os.path.join(os.environ['A24_DATA_DIR'], 'executed'), 'a').write('ran\\n')\n",
        )
        .unwrap();
        agent24_os_packages::test_support::seal_python_script(&dir).unwrap();
    }

    fn catalogue_from_found(
        found: Vec<agent24_os_packages::discovery::Discovered>,
    ) -> Vec<Installed> {
        found
            .into_iter()
            .map(|d| Installed {
                name: d.manifest.name().to_owned(),
                version: d.manifest.version().to_owned(),
                build: Build::Package(Box::new(Package {
                    manifest: d.manifest,
                    dir: d.dir,
                    digest: d.digest,
                    signing_team: None,
                    market: None,
                    first_party: Default::default(),
                    dev: false,
                })),
            })
            .collect()
    }

    /// Scan has already accepted the package. Cancelling before the first
    /// spawn must not register its tool, must not publish its route, and
    /// must not run it. `supervisors.close()` is not what stops it: the
    /// token is.
    #[tokio::test]
    async fn a_cancel_after_scan_registers_nothing_and_spawns_nothing() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_tooled_package(&packages, "remote");
        let shutdown = tokio_util::sync::CancellationToken::new();
        let scan = agent24_os_packages::test_support::scan(&packages, &shutdown);
        assert_eq!(scan.found.len(), 1, "refused: {:?}", scan.refused);
        let catalogue = catalogue_from_found(scan.found);

        let mut live = agent24_domain::tool::ModuleToolRegistry::new();
        let mut live_ops = std::collections::HashSet::new();
        crate::server::register_discovered_module_tools(
            &catalogue,
            &tokio_util::sync::CancellationToken::new(),
            &mut live,
            &mut live_ops,
        );
        assert!(
            live.get("remote.list-notes").is_some(),
            "the tool was not registered while the token was live"
        );
        let (live, _) = crate::server::module_tools_if_live(
            &tokio_util::sync::CancellationToken::new(),
            live,
            live_ops,
        );
        assert!(live.get("remote.list-notes").is_some());

        shutdown.cancel();
        let mut registry = agent24_domain::tool::ModuleToolRegistry::new();
        let mut ops = std::collections::HashSet::new();
        crate::server::register_discovered_module_tools(
            &catalogue,
            &shutdown,
            &mut registry,
            &mut ops,
        );
        assert!(
            registry.is_empty(),
            "tools were registered after the scan's token was cancelled"
        );
        let (published, published_ops) =
            crate::server::module_tools_if_live(&shutdown, live, std::collections::HashSet::new());
        assert!(
            published.is_empty(),
            "a filled registry was published after cancel"
        );
        assert!(published_ops.is_empty());

        let mut host = test_host(tmp.path());
        host.shutdown = shutdown;
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &catalogue,
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("shutting down"), "{why}"),
            other => panic!("mounted after cancel: {other:?}"),
        }
        assert!(
            host.supervisors.statuses().is_empty(),
            "a supervisor was started"
        );
        assert_eq!(
            get(&app, "/api/v1/remote/hi").await.status(),
            StatusCode::NOT_FOUND,
            "the package route was published"
        );
        assert!(
            !root.join("remote").join("executed").exists(),
            "the package ran"
        );
        assert!(host.supervisors.close().is_empty());
    }

    /// `bin/mod` is a tiny C program compiled with the system `cc`: a native
    /// executable for this machine (the package must pass the native-format
    /// check), far under the payload limit (a copy of this debug test binary
    /// is over 512 MiB on Linux), and not a platform binary macOS would kill
    /// when copied (a copy of `/bin/sh` is). It appends one marker line per
    /// run to `$A24_DATA_DIR/executed` and exits 3.
    fn write_integrity_marker(packages: &Path, name: &str) -> std::path::PathBuf {
        let dir = packages.join(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/mod\n"
            ),
        )
        .unwrap();
        agent24_os_packages::test_support::compile_c(
            &dir,
            "bin/mod",
            "#include <stdio.h>\n#include <stdlib.h>\n\
             int main(void) {\n\
               const char *d = getenv(\"A24_DATA_DIR\");\n\
               if (d) { char p[4096]; snprintf(p, sizeof p, \"%s/executed\", d);\n\
                 FILE *f = fopen(p, \"a\"); if (f) { fputs(\"ran\\n\", f); fclose(f); } }\n\
               return 3;\n}\n",
        )
        .expect("these tests need a C compiler (`cc`) to build a native module");
        agent24_os_packages::test_support::seal(&dir, &["bin/mod"]).unwrap();
        dir
    }

    fn arm_hash_pause(
        prefix: &std::path::Path,
        pause_at_session: u32,
    ) -> (
        agent24_components::integrity::HashProgressGuard,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let once = Arc::new(AtomicBool::new(false));
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let guard = agent24_components::integrity::install_hash_progress_hook(
            prefix,
            Arc::new(move || {
                if agent24_components::integrity::hash_sessions() < pause_at_session {
                    return;
                }
                if once.swap(true, Ordering::SeqCst) {
                    return;
                }
                let _ = entered_tx.send(());
                if let Some(rx) = release_rx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    let _ = rx.recv();
                }
            }),
        );
        (guard, entered_rx, release_tx)
    }

    /// The startup hash is already inside a file when shutdown fires.
    /// Nothing is discovered and the marker script does not run.
    #[tokio::test]
    async fn a_cancel_during_startup_hash_discovers_nothing_and_spawns_nothing() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let dir = write_integrity_marker(&packages, "remote");
        let cancel = tokio_util::sync::CancellationToken::new();
        let scan = {
            let (_guard, entered, release) = arm_hash_pause(&dir, 1);
            let scan_root = packages.clone();
            let scan_cancel = cancel.clone();
            let worker = std::thread::spawn(move || {
                agent24_os_packages::test_support::scan(&scan_root, &scan_cancel)
            });
            tokio::task::spawn_blocking(move || {
                entered.recv_timeout(std::time::Duration::from_secs(30))
            })
            .await
            .unwrap()
            .expect("startup hash never paused");
            cancel.cancel();
            release.send(()).unwrap();
            worker.join().unwrap()
        };
        assert!(
            scan.found.is_empty(),
            "discovered: {:?}",
            scan.found
                .iter()
                .map(|d| d.manifest.name())
                .collect::<Vec<_>>()
        );
        assert!(scan.cancelled.iter().any(|path| path == &dir));
        assert!(
            scan.refused
                .iter()
                .all(|r| !r.why.contains("hash_mismatch")),
            "{:?}",
            scan.refused
        );
        let mut host = test_host(tmp.path());
        host.shutdown = cancel;
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &catalogue_from_found(scan.found),
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert!(reports.is_empty(), "{reports:?}");
        assert!(host.supervisors.statuses().is_empty());
        assert_eq!(
            get(&app, "/api/v1/remote/hi").await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(!root.join("remote").join("executed").exists());
    }

    /// Recheck is inside the payload hash, not waiting to start, when the
    /// token fires. The crash loop must not spawn a second time.
    #[tokio::test]
    async fn a_cancel_during_recheck_hash_does_not_spawn_again() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_integrity_marker(&packages, "remote");
        let mut host = test_host(tmp.path());
        host.timings.backoff_base = std::time::Duration::from_millis(50);
        let shutdown = host.shutdown.clone();
        let catalogue = discovered(&packages);
        let package_dir = packages.join("remote");
        // Session 1 is the pre-route recheck, session 2 is the supervisor's
        // attempt-1 recheck, session 3 is the restart recheck. Pausing earlier
        // cancels the first spawn. Dropping either pre-spawn check or the
        // restart check means session 3 never starts and this wait times out.
        let (_guard, entered, release) = arm_hash_pause(&package_dir, 3);
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (_, _, _) = mount_all(
            &catalogue,
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        tokio::task::spawn_blocking(move || {
            entered.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .unwrap()
        .expect("recheck never reached the hash");
        shutdown.cancel();
        release.send(()).unwrap();
        let mut status = host.supervisors.statuses().remove("remote").unwrap();
        let settled = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            status.wait_for(|s| {
                matches!(
                    s,
                    agent24_os_proto::supervisor::Status::PackageChanged { .. }
                        | agent24_os_proto::supervisor::Status::Backoff { failures: 2, .. }
                        | agent24_os_proto::supervisor::Status::Running
                )
            }),
        )
        .await
        .expect("never settled")
        .unwrap()
        .clone();
        let agent24_os_proto::supervisor::Status::PackageChanged { reason, code } = &settled else {
            panic!("spawned again after the hash was cancelled: {settled:?}");
        };
        assert_eq!(reason, "cancelled");
        assert!(
            code.is_none(),
            "cancel is not an integrity refusal: {code:?}"
        );
        let marker =
            std::fs::read_to_string(root.join("remote").join("executed")).unwrap_or_default();
        assert_eq!(marker.lines().count(), 1, "runs: {marker:?}");
        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// T7. The scan already accepted the package. A byte changed before the
    /// pre-spawn recheck must not register a tool, must not publish a route,
    /// and must not run. Making [`retain_rechecked`] keep every package turns
    /// the tool assertion red.
    #[tokio::test]
    async fn t7_a_file_changed_after_scan_registers_nothing_and_spawns_nothing() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let dir = write_integrity_marker(&packages, "remote");
        let shutdown = tokio_util::sync::CancellationToken::new();
        let policy = agent24_os_packages::test_support::signature_policy();
        let scan = agent24_os_packages::test_support::scan(&packages, &shutdown);
        assert_eq!(scan.found.len(), 1, "refused: {:?}", scan.refused);
        let mut catalogue = catalogue_from_found(scan.found);
        let bin = dir.join("bin/mod");
        agent24_os_packages::test_support::make_writable(&bin).unwrap();
        let mut bytes = std::fs::read(&bin).unwrap();
        bytes.push(0);
        std::fs::write(&bin, bytes).unwrap();

        let dropped = retain_rechecked(&mut catalogue, &shutdown, &policy);
        assert!(
            catalogue.is_empty(),
            "a tampered package stayed on the catalogue"
        );
        assert_eq!(
            dropped[0].integrity,
            Some(agent24_components::integrity::IntegrityReason::HashMismatch)
        );

        let mut registry = agent24_domain::tool::ModuleToolRegistry::new();
        let mut ops = std::collections::HashSet::new();
        crate::server::register_discovered_module_tools(
            &catalogue,
            &tokio_util::sync::CancellationToken::new(),
            &mut registry,
            &mut ops,
        );
        assert!(
            registry.is_empty(),
            "the tampered package registered a tool"
        );

        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &catalogue,
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert!(
            reports.iter().all(|r| r.name != "remote"),
            "the tampered package was mounted: {reports:?}"
        );
        assert!(host.supervisors.statuses().is_empty());
        assert_eq!(
            get(&app, "/api/v1/remote/hi").await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(!root.join("remote").join("executed").exists());
        assert!(host.supervisors.close().is_empty());
    }

    /// T7. The catalogue was already filtered. A byte changed before
    /// `mount_package` publishes routes must still 404 and must not run.
    /// Deleting the pre-route recheck publishes the namespace (this assertion
    /// goes red) even when the supervisor's attempt-1 check still blocks the
    /// process.
    #[tokio::test]
    async fn t7_a_file_changed_before_the_route_is_not_mounted() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let dir = write_integrity_marker(&packages, "remote");
        let shutdown = tokio_util::sync::CancellationToken::new();
        let policy = agent24_os_packages::test_support::signature_policy();
        let scan = agent24_os_packages::test_support::scan(&packages, &shutdown);
        let mut catalogue = catalogue_from_found(scan.found);
        assert!(retain_rechecked(&mut catalogue, &shutdown, &policy).is_empty());
        let bin = dir.join("bin/mod");
        agent24_os_packages::test_support::make_writable(&bin).unwrap();
        let mut bytes = std::fs::read(&bin).unwrap();
        bytes.push(1);
        std::fs::write(&bin, bytes).unwrap();

        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (app, reports, _) = mount_all(
            &catalogue,
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].outcome {
            MountOutcome::RefusedFor(RefusalReason::PackageIntegrity(reason), _) => {
                assert_eq!(
                    *reason,
                    agent24_components::integrity::IntegrityReason::HashMismatch
                );
            }
            other => panic!("expected an integrity refusal, got {other:?}"),
        }
        assert!(host.supervisors.statuses().is_empty());
        assert_eq!(
            get(&app, "/api/v1/remote/hi").await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(!root.join("remote").join("executed").exists());
        assert!(host.supervisors.close().is_empty());
    }

    /// A host with one package, `remote`, started and Running.
    pub(crate) async fn running_package(tmp: &Path) -> ProcessHost {
        running_package_with(tmp, PACKAGE_MODULE).await
    }

    /// [`running_package`] with a caller-chosen module script.
    async fn running_package_with(tmp: &Path, script: &str) -> ProcessHost {
        let packages = tmp.join("packages");
        write_package_with(&packages, "remote", "[]", script);
        let host = test_host(tmp);
        let hub = crate::events::EventsHub::default();
        let _ = mount_all(
            &discovered(&packages),
            &tmp.join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        let mut status = host.supervisors.statuses().remove("remote").unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            status.wait_for(|s| *s == agent24_os_proto::supervisor::Status::Running),
        )
        .await
        .expect("the package never ran")
        .unwrap();
        host
    }

    /// `PACKAGE_MODULE` that appends one line to `exits` each time its process
    /// ends (SIGTERM is turned into a normal exit so `atexit` runs). The file's
    /// line count is how many times the module was actually stopped: a module
    /// stopped by both the disable and the shutdown would not show up in any
    /// list length, but a process only ends once, and the stop of an already
    /// stopped one would be a second `SIGTERM` to nothing — so exactly one
    /// line, together with the stop record, pins "stopped once, by one side".
    ///
    /// SIGTERM is not handled by a Python-level handler on the main thread:
    /// that handler only runs once the main thread leaves its blocking
    /// `readline`, and a signal arriving just before the main thread blocks
    /// (a stop right after the handshake) is never noticed. The stop then
    /// waits out its grace and SIGKILLs, `atexit` never runs and no exit line
    /// is written: the flake of #1499. Instead the C-level handler writes to a
    /// wakeup fd — whichever thread takes the signal, whenever it arrives — and
    /// a watcher thread runs the `atexit` hooks and exits.
    fn counting_module(exits: &Path) -> String {
        format!(
            "import atexit, os, signal, threading\n\
             _r, _w = os.pipe()\n\
             os.set_blocking(_w, False)\n\
             signal.set_wakeup_fd(_w)\n\
             signal.signal(signal.SIGTERM, lambda *_: None)\n\
             def _on_term():\n    os.read(_r, 1)\n    atexit._run_exitfuncs()\n    os._exit(0)\n\
             threading.Thread(target=_on_term, daemon=True).start()\n\
             def _mark():\n    with open({exits:?}, 'a') as f:\n        f.write('exit\\n')\n\
             atexit.register(_mark)\n{PACKAGE_MODULE}"
        )
    }

    /// How many times the counting module's process has ended.
    fn exits(exits: &Path) -> usize {
        std::fs::read_to_string(exits).map_or(0, |t| t.lines().count())
    }

    /// A request held in flight on `remote`'s current generation until the
    /// returned guard is dropped. A drain waits for in-flight requests, so
    /// while this is held a `disable` is *still disabling* — the handover
    /// to the shutdown no longer depends on how fast the module stops.
    fn hold_in_flight(host: &ProcessHost) -> agent24_os_proto::drain::InFlight {
        host.supervisors
            .running_slot("remote")
            .expect("the running module")
            .get()
            .admit_request(
                "held".to_owned(),
                [0; 32],
                std::time::Instant::now(),
                std::time::Duration::from_secs(120),
            )
            .expect("a Running generation admits the request")
    }

    /// A disable and the shutdown racing for the same module, on two threads
    /// at once: whichever wins, the module is handed to the shutdown exactly
    /// once — as a module to stop, or as a disable's stop to wait for — never
    /// both and never neither (SUP-5).
    ///
    /// A request is held in flight, so a disable that wins is *still stopping*
    /// when `close` runs (its drain waits for the request) and is handed over.
    /// Without it the module could stop before `close` and be filtered out,
    /// leaving both lists empty. The process's own exit count then proves it
    /// was stopped once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_disable_racing_the_shutdown_hands_the_module_over_exactly_once() {
        for _ in 0..5 {
            let tmp = tempfile::Builder::new()
                .prefix("a24")
                .tempdir_in("/tmp")
                .unwrap();
            let marks = tmp.path().join("exits");
            let host = Arc::new(running_package_with(tmp.path(), &counting_module(&marks)).await);
            let held = hold_in_flight(&host);
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let disable = {
                let (host, barrier) = (host.clone(), barrier.clone());
                let rt = tokio::runtime::Handle::current();
                std::thread::spawn(move || {
                    let _rt = rt.enter();
                    barrier.wait();
                    host.supervisors
                        .disable(
                            "remote",
                            std::time::Duration::from_secs(60),
                            std::future::pending(),
                        )
                        .is_some()
                })
            };
            let close = {
                let (host, barrier) = (host.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    host.supervisors.close()
                })
            };
            let disabled = disable.join().unwrap();
            let closed = close.join().unwrap();
            assert_eq!(
                closed.running.len() + closed.disabling.len(),
                1,
                "handed over twice or not at all"
            );
            assert_eq!(disabled, closed.disabling.len() == 1);
            assert_eq!(exits(&marks), 0, "nothing has stopped it yet");
            drop(held);
            for s in closed.running {
                s.handle.stop().await.expect("a clean stop");
            }
            for stop in closed.disabling {
                stop.task.await.unwrap();
            }
            assert_eq!(exits(&marks), 1, "stopped once, not by both sides");
        }
    }

    /// K1-6a-G §2.5: a disabled module is surely stopped only once its stop
    /// says the process is gone; never once the shutdown owns every run.
    #[test]
    fn only_a_module_whose_stop_ended_is_surely_stopped() {
        use agent24_os_proto::supervisor::Status;
        let supervisors = Supervisors::default();
        assert!(supervisors.surely_stopped("never-started"));
        let (status, rx) = tokio::sync::watch::channel(Status::Stopping);
        supervisors.mark_disabled("m", rx);
        assert!(!supervisors.surely_stopped("m"), "still stopping");
        status.send_replace(Status::StopFailed {
            error: "x".to_owned(),
        });
        assert!(!supervisors.surely_stopped("m"), "not confirmed gone");
        status.send_replace(Status::Stopped);
        assert!(supervisors.surely_stopped("m"));
        let _ = supervisors.close();
        assert!(!supervisors.surely_stopped("never-started"));
    }

    /// `disable` takes one module out of the list and stops it — once — and
    /// hands that stop to the shutdown rather than the module itself, so
    /// the shutdown waits for it and does not stop it twice (SUP-5).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_module_is_stopped_by_the_disable_or_the_shutdown_never_both() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let marks = tmp.path().join("exits");
        let host = running_package_with(tmp.path(), &counting_module(&marks)).await;
        // Held in flight: the disable's drain waits for it, so the module is
        // still being stopped when `close` runs, however fast the machine is.
        // (`never()` is only the shutdown's cut-off; it does not hold the
        // module up, and without this the stop could finish before `close`
        // and be filtered out of `disabling`.)
        let held = hold_in_flight(&host);
        let drain = std::time::Duration::from_secs(60);
        let never = std::future::pending::<()>;
        assert!(host.supervisors.disable("nope", drain, never()).is_none());
        assert!(!host.supervisors.is_disabled("remote"));
        assert!(!host.supervisors.surely_stopped("remote"), "in the list");
        let current = host
            .supervisors
            .disable("remote", drain, never())
            .expect("the running module")
            .current;
        assert!(host.supervisors.is_disabled("remote"));
        assert!(
            host.supervisors.disable("remote", drain, never()).is_none(),
            "disabled twice"
        );
        let closed = host.supervisors.close();
        assert!(closed.running.is_empty(), "the shutdown got it too");
        assert_eq!(
            closed.disabling.len(),
            1,
            "the disable's stop, not waited for"
        );
        assert!(
            closed.disabling.iter().all(|d| !d.task.is_finished()),
            "still stopping: its request is in flight"
        );
        assert_eq!(exits(&marks), 0, "not stopped before the request ends");
        // Let the request go: the drain ends idle, then the module is stopped.
        drop(held);
        let records: Vec<_> = closed.disabling.iter().map(|d| d.record.clone()).collect();
        for stop in closed.disabling {
            stop.task.await.unwrap();
        }
        assert_eq!(
            current.get().state(),
            agent24_os_proto::drain::DrainState::Revoked
        );
        let record = records[0].snapshot();
        assert_eq!(
            record.drain.map(|d| d.ended_by),
            Some(agent24_os_proto::stop_record::DrainEndedBy::Idle)
        );
        assert_eq!(
            record.supervisor,
            Some(agent24_os_proto::stop_record::SupervisorEnd::Stopped)
        );
        assert_eq!(exits(&marks), 1, "stopped exactly once, by the disable");
        assert!(
            host.supervisors.disable("remote", drain, never()).is_none(),
            "a disable after the shutdown began"
        );
    }

    /// A disabled package is never started — the same rule as a compiled-in
    /// module that is never constructed — and its namespace says so.
    #[tokio::test]
    async fn a_disabled_package_is_never_started() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "remote");
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(r#"{"domainOs": {"remote": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        assert!(
            host.supervisors.close().is_empty(),
            "a disabled package was started"
        );
        assert_eq!(
            body_json(get(&app, "/api/v1/remote/hi").await).await["error"]["code"],
            "module_disabled"
        );
    }

    /// Switching a package off does not drop its D9 list: the manifest was
    /// already read, and `/components` still has to say what it would provide.
    #[tokio::test]
    async fn a_disabled_package_still_carries_its_manifest_capabilities() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "remote");
        amend_manifest(&packages, "remote", "provides:\n  - id: remote-ping\n");
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(r#"{"domainOs": {"remote": {"enabled": false}}}"#);
        let (_, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        let d9 = reports[0]
            .d9
            .as_ref()
            .expect("disabled package still has D9");
        assert!(!d9.in_process);
        assert_eq!(d9.provides.len(), 1);
        assert_eq!(d9.provides[0].id, "remote-ping");
        assert!(d9.provides[0].tools.is_empty());
    }

    #[tokio::test]
    async fn a_mounted_in_process_module_reports_its_declared_capabilities() {
        let yaml = format!(
            "{}\nprovides:\n  - id: demo-tasks\n",
            manifest_yaml("demo", "in_process_crate")
        );
        let module = FakeModule::from_yaml(&yaml, false);
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let (_, reports) = mount(&[entry(module)], tmp.path(), &hub).await;
        assert!(matches!(reports[0].outcome, MountOutcome::Mounted));
        let d9 = reports[0]
            .d9
            .as_ref()
            .expect("mounted in-process module carries D9");
        assert!(d9.in_process);
        assert_eq!(d9.provides.len(), 1);
        assert_eq!(d9.provides[0].id, "demo-tasks");
        assert!(d9.provides[0].tools.is_empty());
        assert_eq!(d9.requires_kernel, vec!["events".to_owned()]);
    }

    /// `domain-os.yml` is user-installed, so its `provides` cannot take an id the
    /// registry or a builtin owns. Refused (not degraded, not mounted), also when
    /// the user switched the package off, and it lists no capability.
    #[tokio::test]
    async fn a_package_declaring_a_reserved_capability_id_is_refused() {
        for (id, enabled) in [
            ("model-gateway", true),
            ("nostr-dm", true),
            ("mcp-files", true),
            ("knowledge", true),
            ("documents", true),
            ("model-gateway", false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let packages = tmp.path().join("packages");
            write_package(&packages, "remote");
            amend_manifest(&packages, "remote", &format!("provides:\n  - id: {id}\n"));
            let hub = crate::events::EventsHub::default();
            let cfg = config_from(&format!(
                r#"{{"domainOs": {{"remote": {{"enabled": {enabled}}}}}}}"#
            ));
            let (app, reports, _) = mount_all(
                &discovered(&packages),
                &tmp.path().join("os"),
                &hub,
                Ok(&cfg),
                &no_models(),
                None,
                Err("no process host in this test"),
                &test_approval_broker(&hub).await,
                test_callback_deps().await,
            )
            .await;
            match &reports[0].outcome {
                MountOutcome::RefusedFor(RefusalReason::ReservedCapabilityId, _) => {}
                other => panic!("{id} (enabled={enabled}): expected RefusedFor, got {other:?}"),
            }
            assert!(reports[0].d9.as_ref().unwrap().provides.is_empty(), "{id}");
            assert_eq!(
                get(&app, "/api/v1/remote/hi").await.status(),
                StatusCode::NOT_FOUND,
                "{id}: a refused package has no routes"
            );
        }
    }

    /// Positive control for the test above: an ordinary id still mounts, so the
    /// refusal is about the id and not about `provides` in general.
    #[tokio::test]
    async fn a_package_declaring_an_ordinary_capability_id_is_not_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "remote");
        amend_manifest(&packages, "remote", "provides:\n  - id: remote-ping\n");
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(r#"{"domainOs": {"remote": {"enabled": false}}}"#);
        let (_, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        assert_eq!(reports[0].d9.as_ref().unwrap().provides.len(), 1);
    }

    /// The same rule for a compiled-in module, found after construction. And the
    /// registry's own provider is allowed its id: `documents` declares `documents`.
    #[tokio::test]
    async fn an_in_process_module_declaring_a_reserved_capability_id_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let bad = FakeModule::from_yaml(
            &format!(
                "{}\nprovides:\n  - id: model-gateway\n",
                manifest_yaml("demo", "in_process_crate")
            ),
            false,
        );
        let (_, reports) = mount(&[entry(bad.clone())], tmp.path(), &hub).await;
        match &reports[0].outcome {
            MountOutcome::RefusedFor(RefusalReason::ReservedCapabilityId, _) => {}
            other => panic!("expected RefusedFor, got {other:?}"),
        }
        assert!(reports[0].d9.as_ref().unwrap().provides.is_empty());
        assert!(bad.opened().is_none(), "a refused module opens no store");

        let own = FakeModule::from_yaml(
            &format!(
                "{}\nprovides:\n  - id: documents\n",
                manifest_yaml("documents", "in_process_crate")
            ),
            false,
        );
        let tmp2 = tempfile::tempdir().unwrap();
        let (_, reports) = mount(&[entry(own)], tmp2.path(), &hub).await;
        assert!(
            matches!(reports[0].outcome, MountOutcome::Mounted),
            "{:?}",
            reports[0].outcome
        );
    }

    /// `mount_all` over `packages` with the knobs the tests above use.
    async fn mount_packages(tmp: &Path, packages: &Path, cfg: &str) -> Vec<MountReport> {
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(cfg);
        let (_, reports, _) = mount_all(
            &discovered(packages),
            &tmp.join("os"),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        reports
    }

    /// Append YAML and seal again. `generate` republishes mode 0400, so the
    /// file is made writable first.
    fn amend_manifest(packages: &Path, name: &str, extra: &str) {
        let dir = packages.join(name);
        let yml = dir.join("domain-os.yml");
        agent24_os_packages::test_support::make_writable(&yml).unwrap();
        let mut text = std::fs::read_to_string(&yml).unwrap();
        text.push_str(extra);
        std::fs::write(&yml, text).unwrap();
        agent24_os_packages::test_support::seal(&dir, &["bin/launch"]).unwrap();
    }

    fn append_provides(packages: &Path, name: &str, ids: &[&str]) {
        let mut extra = String::from("provides:\n");
        for id in ids {
            extra.push_str(&format!("  - id: {id}\n"));
        }
        amend_manifest(packages, name, &extra);
    }

    fn outcome_of<'a>(reports: &'a [MountReport], name: &str) -> &'a MountOutcome {
        &reports.iter().find(|r| r.name == name).unwrap().outcome
    }

    /// A user package cannot take a builtin component's name to pass for its
    /// provider: `hyphae` declaring `nostr-dm` is refused for the NAME, with or
    /// without the capability, and also when disabled.
    #[tokio::test]
    async fn a_package_named_like_a_builtin_component_is_refused() {
        for (name, enabled) in [
            ("hyphae", true),
            ("idoris", true),
            ("knowledge", true),
            ("open-design", true),
            ("ark", true),
            ("hyphae", false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let packages = tmp.path().join("packages");
            write_package(&packages, name);
            append_provides(&packages, name, &["nostr-dm"]);
            let cfg = format!(r#"{{"domainOs": {{"{name}": {{"enabled": {enabled}}}}}}}"#);
            let reports = mount_packages(tmp.path(), &packages, &cfg).await;
            assert!(
                matches!(
                    outcome_of(&reports, name),
                    MountOutcome::RefusedFor(RefusalReason::ReservedComponentName, _)
                ),
                "{name} (enabled={enabled}): {:?}",
                outcome_of(&reports, name)
            );
            assert!(reports[0].d9.as_ref().unwrap().provides.is_empty());
        }
    }

    /// Documents is installed by the desktop and may come from another build, so
    /// a `documents` package is admitted whatever its manifest bytes are (here
    /// they differ from the bundled file). Positive control for the name test.
    #[tokio::test]
    async fn a_documents_package_with_a_different_digest_still_mounts() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "documents");
        append_provides(&packages, "documents", &["documents"]);
        let bundled = include_bytes!("../../agent24-documents/domain-os.yml");
        let installed = std::fs::read(packages.join("documents").join("domain-os.yml")).unwrap();
        assert_ne!(
            installed,
            bundled.to_vec(),
            "the fixture must differ from the bundled file"
        );
        let reports = mount_packages(tmp.path(), &packages, "{}").await;
        assert_eq!(reports.len(), 1);
        assert!(
            !matches!(
                reports[0].outcome,
                MountOutcome::Refused(_) | MountOutcome::RefusedFor(..)
            ),
            "{:?}",
            reports[0].outcome
        );
        assert_eq!(reports[0].d9.as_ref().unwrap().provides.len(), 1);
    }

    /// The identity directory after a package pass. A package reserved by the
    /// directory, found in the directory it is expected in and declaring what it
    /// owns, claims its reserved identity. An ordinary package claims its own
    /// name, and another form is then refused that name. A package carrying an
    /// id reserved for another origin, or a reserved package id from another
    /// directory, is refused and claims nothing.
    #[tokio::test]
    async fn admitted_packages_claim_their_ids_and_squatters_claim_nothing() {
        use agent24_components::identity::Conflict;
        let identity = crate::component_manifest::identity_directory();
        let expected = identity
            .all_reserved()
            .find(|entry| entry.origin.kind() == OriginKind::Package)
            .expect("one reserved identity is a package")
            .clone();
        let other = identity
            .all_reserved()
            .find(|entry| entry.origin.kind() == OriginKind::Resident)
            .expect("one reserved identity is a resident service")
            .id
            .clone();
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, &expected.id);
        let provides: Vec<&str> = expected.provides.iter().map(String::as_str).collect();
        append_provides(&packages, &expected.id, &provides);
        write_package(&packages, &other);
        write_package(&packages, "remote");
        // The reserved package id, from a directory it is not expected in.
        write_package(&packages, "elsewhere");
        let yml = packages.join("elsewhere").join("domain-os.yml");
        agent24_os_packages::test_support::make_writable(&yml).unwrap();
        let text = std::fs::read_to_string(&yml).unwrap();
        std::fs::write(&yml, text.replace("elsewhere", &expected.id)).unwrap();
        agent24_os_packages::test_support::seal(&packages.join("elsewhere"), &["bin/launch"])
            .unwrap();

        let hub = crate::events::EventsHub::default();
        let cfg = config_from("{}");
        let (_, reports, _) = mount_all_with_refusals(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            &[],
            &identity,
            test_callback_deps().await,
            None,
        )
        .await;
        assert_eq!(reports.len(), 4);
        let refused_names: Vec<&str> = reports
            .iter()
            .filter(|r| {
                matches!(
                    r.outcome,
                    MountOutcome::Refused(_) | MountOutcome::RefusedFor(..)
                )
            })
            .map(|r| r.name.as_str())
            .collect();
        // The squatter of the resident id, and one of the two packages carrying
        // the reserved package id (whichever the pass met second or found in the
        // wrong directory).
        assert_eq!(refused_names.len(), 2, "{reports:?}");
        assert!(refused_names.contains(&other.as_str()), "{refused_names:?}");
        assert!(
            refused_names.contains(&expected.id.as_str()),
            "{refused_names:?}"
        );

        assert_eq!(
            identity.claimed(&expected.id).unwrap().origin,
            expected.origin
        );
        assert_eq!(
            identity.claimed(&expected.id).unwrap().provides,
            expected.provides
        );
        assert!(identity.claimed(&other).is_none());
        assert_eq!(
            identity.claimed("remote").unwrap().origin.kind(),
            OriginKind::Package
        );
        let attach = Origin::Attach {
            manifest_digest: "sha256:0".to_owned(),
        };
        assert_eq!(
            identity.admit("remote", &attach, &[]),
            Err(Conflict::AlreadyClaimed)
        );
        assert_eq!(identity.admit("nobody", &attach, &[]), Ok(()));
    }

    /// An attached module that holds a name keeps it: the same-named package is
    /// refused. Without the claim the package is admitted.
    #[tokio::test]
    async fn a_package_is_refused_a_name_an_attached_module_holds() {
        for attached_first in [true, false] {
            let identity = crate::component_manifest::identity_directory();
            if attached_first {
                let attach = Origin::Attach {
                    manifest_digest: "sha256:0".to_owned(),
                };
                identity.claim("remote", attach, &[]).unwrap();
            }
            let tmp = tempfile::tempdir().unwrap();
            let packages = tmp.path().join("packages");
            write_package(&packages, "remote");
            let hub = crate::events::EventsHub::default();
            let cfg = config_from("{}");
            let (_, reports, _) = mount_all_with_refusals(
                &discovered(&packages),
                &tmp.path().join("os"),
                &hub,
                Ok(&cfg),
                &no_models(),
                None,
                Err("no process host in this test"),
                &test_approval_broker(&hub).await,
                &[],
                &identity,
                test_callback_deps().await,
                None,
            )
            .await;
            assert_eq!(
                reports[0].outcome
                    == MountOutcome::Refused("registered as an attached module".to_owned()),
                attached_first,
                "{:?}",
                reports[0].outcome
            );
            assert_eq!(
                identity.claimed("remote").unwrap().origin.kind(),
                if attached_first {
                    OriginKind::Attach
                } else {
                    OriginKind::Package
                }
            );
        }
    }

    /// A `documents` package may declare only what the compiled-in Documents D9
    /// catalog provides. Anything beyond it is a reserved capability id.
    #[tokio::test]
    async fn a_documents_package_declaring_another_capability_is_refused() {
        for extra in [
            "nostr-dm",
            "model-gateway",
            "mcp-files",
            "not-in-the-catalog",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let packages = tmp.path().join("packages");
            write_package(&packages, "documents");
            append_provides(&packages, "documents", &["documents", extra]);
            let reports = mount_packages(tmp.path(), &packages, "{}").await;
            assert!(
                matches!(
                    reports[0].outcome,
                    MountOutcome::RefusedFor(RefusalReason::ReservedCapabilityId, _)
                ),
                "{extra}: {:?}",
                reports[0].outcome
            );
            assert!(reports[0].d9.as_ref().unwrap().provides.is_empty());
        }
    }

    /// Capability ids are global: the second package declaring one is refused.
    /// The first keeps it (catalogue order), a refused one claims nothing, and
    /// an unrelated id is unaffected.
    #[tokio::test]
    async fn a_second_package_declaring_the_same_capability_id_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        for name in ["alpha", "beta", "gamma", "delta"] {
            write_package(&packages, name);
        }
        append_provides(&packages, "alpha", &["shared-tasks"]);
        append_provides(&packages, "beta", &["shared-tasks"]);
        append_provides(&packages, "gamma", &["shared-tasks", "gamma-own"]);
        append_provides(&packages, "delta", &["gamma-own"]);
        let reports = mount_packages(tmp.path(), &packages, "{}").await;
        let refused = |name: &str| {
            matches!(
                outcome_of(&reports, name),
                MountOutcome::RefusedFor(RefusalReason::DuplicateCapabilityId, _)
            )
        };
        assert!(!refused("alpha"), "{:?}", outcome_of(&reports, "alpha"));
        assert!(refused("beta"));
        assert!(refused("gamma"));
        // gamma was refused, so it never claimed `gamma-own`.
        assert!(!refused("delta"), "{:?}", outcome_of(&reports, "delta"));
    }

    /// F1 (#1578): a module refused for another reason holds no capability id.
    /// `alpha` declares `shared-cap` and is then refused (a package whose
    /// manifest says in-process); `beta` declaring the same id must mount.
    #[tokio::test]
    async fn a_module_refused_for_another_reason_does_not_hold_its_capability_id() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let alpha_yaml = format!(
            "{}\nprovides:\n  - id: shared-cap\n",
            manifest_yaml("alpha", "in_process_crate")
        );
        let alpha = Installed {
            name: "alpha".to_owned(),
            version: "0.1.0".to_owned(),
            build: Build::Package(Box::new(Package {
                manifest: DomainOsManifest::from_yaml(&alpha_yaml).unwrap(),
                dir: tmp.path().join("alpha"),
                digest: "sha256:00".to_owned(),
                signing_team: None,
                market: None,
                first_party: Default::default(),
                dev: false,
            })),
        };
        let beta = FakeModule::from_yaml(
            &format!(
                "{}\nprovides:\n  - id: shared-cap\n",
                manifest_yaml("beta", "in_process_crate")
            ),
            false,
        );
        let (_, reports) = mount(&[alpha, entry(beta)], tmp.path(), &hub).await;
        assert!(
            matches!(outcome_of(&reports, "alpha"), MountOutcome::Refused(_)),
            "{:?}",
            outcome_of(&reports, "alpha")
        );
        assert!(
            matches!(outcome_of(&reports, "beta"), MountOutcome::Mounted),
            "{:?}",
            outcome_of(&reports, "beta")
        );
    }

    /// A daemon that cannot start processes still mounts everything else; each
    /// package degrades to the kernel's 503, with the reason in its report.
    #[tokio::test]
    async fn without_a_process_host_a_package_degrades_with_the_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "remote");
        let hub = crate::events::EventsHub::default();
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Err("the callback directory is not ours"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("not ours"), "{why}"),
            other => panic!("expected Degraded, got {other:?}"),
        }
        let d9 = reports[0]
            .d9
            .as_ref()
            .expect("a package report carries its manifest list");
        assert!(!d9.in_process);
        assert!(d9.provides.is_empty());
        assert_eq!(
            get(&app, "/api/v1/remote/hi").await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    /// A COMPILED-IN entry whose manifest declares an out-of-process provider
    /// is refused, not half-mounted: out-of-process modules are packages
    /// (`Build::Package`, and the real path above), and an in-process type
    /// claiming otherwise is a build mistake. (This used to be the tripwire for
    /// the "takes effect at the next daemon start" promises; since SUP-4 that
    /// is `a_package_is_started_and_proxied`, and the promises still hold — see
    /// the note in `agent24-cli`'s `OsAction`.)
    #[tokio::test]
    async fn a_compiled_in_module_declaring_out_of_process_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::with("remote", "out_of_process_provider", false);
        let (app, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;

        assert!(matches!(reports[0].outcome, MountOutcome::Refused(_)));
        let d9 = reports[0]
            .d9
            .as_ref()
            .expect("refusal after construction still carries the manifest list");
        assert_eq!(d9.name, "remote");
        assert!(
            !d9.in_process,
            "the manifest declared an out-of-process provider"
        );
        assert!(d9.provides.is_empty());
        assert_eq!(d9.requires_kernel, vec!["events".to_owned()]);
        assert!(m.opened().is_none());
        assert_eq!(m.routes_built(), 0);
        assert!(
            !tmp.path().join("remote").exists(),
            "a refused module must not even have a directory created for it"
        );
        assert_eq!(
            get(&app, "/api/v1/remote/ping").await.status(),
            StatusCode::NOT_FOUND,
            "a refused module must have NO routes, not 503 ones"
        );
    }

    #[tokio::test]
    async fn a_failed_store_degrades_only_that_module() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let bad = FakeModule::with("broken", "in_process_crate", true);
        let good = FakeModule::new("healthy");
        let (app, reports) = mount(&[entry(bad), entry(good)], tmp.path(), &hub).await;

        assert!(matches!(reports[0].outcome, MountOutcome::Degraded(_)));
        assert_eq!(reports[1].outcome, MountOutcome::Mounted);

        // Every path under the broken namespace 503s with the v1 envelope — and
        // it is the KERNEL's 503, so it is served even though the module's own
        // handlers were never mounted.
        for path in ["/api/v1/broken/ping", "/api/v1/broken/anything/else"] {
            let r = get(&app, path).await;
            assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
            let j = body_json(r).await;
            assert_eq!(j["error"]["code"], "module_unavailable");
            assert!(j["error"]["message"].as_str().unwrap().contains("broken"));
        }
        // The healthy module is untouched.
        assert_eq!(
            get(&app, "/api/v1/healthy/ping").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_modules_events_reach_the_hub_stamped_with_its_own_name() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let mut rx = hub.subscribe();
        let m = FakeModule::new("emitter");
        let (app, _) = mount(&[entry(m)], tmp.path(), &hub).await;

        assert_eq!(
            get(&app, "/api/v1/emitter/ping").await.status(),
            StatusCode::OK
        );
        let (_, body) = rx.try_recv().expect("the module's event reached the hub");
        match body {
            EventBody::Module(p) => {
                assert_eq!(p.module, "emitter");
                assert_eq!(p.kind, "ping.served");
            }
            other => panic!("expected a Module event, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_name_that_collides_with_a_kernel_route_is_refused_not_panicked() {
        // Without this refusal, `merge` panics with "Overlapping method route" and
        // the daemon never starts — a third-party domain OS could brick the
        // process by choosing a name. The module here registers `/` under
        // `/api/v1/health`, which is exactly the colliding shape.
        struct RootRouteModule(DomainOsManifest);
        #[async_trait::async_trait]
        impl DomainModule for RootRouteModule {
            fn manifest(&self) -> &DomainOsManifest {
                &self.0
            }
            async fn open_store(&self, _dir: &Path) -> DomainResult<()> {
                Ok(())
            }
            fn routes(&self, _ctx: Arc<dyn KernelCtx>) -> Router {
                Router::new().route("/", axum::routing::get(|| async { "module" }))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = Arc::new(RootRouteModule(
            DomainOsManifest::from_yaml(&manifest_yaml("health", "in_process_crate")).unwrap(),
        ));
        let (modules, reports) = mount(&[entry(m)], tmp.path(), &hub).await;
        assert!(
            matches!(reports[0].outcome, MountOutcome::Refused(_)),
            "got {:?}",
            reports[0].outcome
        );
        // And the router it produced still merges into the kernel's without panicking.
        let kernel: Router =
            Router::new().route("/api/v1/health", axum::routing::get(|| async { "k" }));
        let merged = kernel.merge(modules);
        assert_eq!(
            get(&merged, "/api/v1/health").await.status(),
            StatusCode::OK
        );
    }

    /// COMM-2a reservation: a domain-OS package declaring `name: comm` (and
    /// therefore, by `DomainOsManifest::validate`'s own rule, `route_namespace:
    /// /api/v1/comm`) must be REFUSED by the mounter, not mounted — `/api/v1/comm`
    /// is `comm_routes.rs`'s real mount, merged into `module_routes` outside
    /// this mounter entirely. Without this refusal such a package would either
    /// panic the daemon at merge time (an "Overlapping method route" panic,
    /// same failure mode as `a_name_that_collides_with_a_kernel_route_is_refused_not_panicked`)
    /// or — depending on merge order — silently shadow the real comm routes.
    #[tokio::test]
    async fn a_module_named_comm_is_refused_not_mounted() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("comm");
        let (_, reports) = mount(&[entry(m)], tmp.path(), &hub).await;
        match &reports[0].outcome {
            MountOutcome::Refused(why) => assert!(
                why.contains("kernel route segment"),
                "expected the reserved-segment refusal, got {why:?}"
            ),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    /// Pin `RESERVED_KERNEL_SEGMENTS` against the kernel router's own source, in
    /// BOTH directions.
    ///
    /// A missing entry reappears as a startup panic. A STALE entry is just as bad
    /// and much quieter — and this is not hypothetical: when ME-1b-b deleted
    /// Sin90's seven hardcoded routes, `"sin90"` left in this list would have made
    /// the kernel refuse to mount its own first domain OS, and a one-directional
    /// "every kernel segment is reserved" check would have stayed green through
    /// it. The equality assertion is what forced that entry out.
    ///
    /// **It is a heuristic, and its limits are the point of saying so.** It scans
    /// literal `"/api/v1/<seg>` strings inside one function's source, so a route
    /// built from a `const`, a `format!`, a macro, or a helper that returns a
    /// router would be invisible to it — as would a route registered outside this
    /// function. It catches the way routes are actually written here today; it is
    /// not a proof. The durable fix is a router builder that records each segment
    /// as it registers it, which is worth doing when the first of those forms
    /// appears.
    #[test]
    fn reserved_segments_match_the_kernel_routes_exactly() {
        let src = include_str!("server.rs");
        let start = src
            .find("pub fn build_router_with_modules")
            .expect("build_router_with_modules must exist");
        // The function ends at the first column-zero `}` — every brace inside it is
        // indented by rustfmt.
        let body = &src[start..];
        let end = body
            .find("\n}\n")
            .expect("function must be brace-terminated");
        let body = &body[..end];

        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (i, _) in body.match_indices("\"/api/v1/") {
            let rest = &body[i + "\"/api/v1/".len()..];
            let seg = rest
                .split(['/', '"', '{'])
                .next()
                .unwrap_or("")
                .trim_end_matches('/');
            if !seg.is_empty() {
                seen.insert(seg);
            }
        }
        let reserved: BTreeSet<&str> = RESERVED_KERNEL_SEGMENTS.iter().copied().collect();
        // COMM-2a: `/api/v1/comm/*` is mounted by `server::serve` itself
        // (`module_routes.merge(crate::comm_routes::build(..).await)`), not
        // as a literal route inside `build_router_with_modules` — so this
        // source-string scan can never see it. Reserved deliberately
        // (`RESERVED_KERNEL_SEGMENTS`'s own doc comment), just not through
        // this heuristic; excluded from the "stale" side only, so a REAL
        // stale entry elsewhere is still caught.
        // `briefings` is reserved for a different reason: the kernel routed it
        // until R-20 and keeps the name so no attached module can take it.
        const EXTRA_RESERVED_NOT_IN_BUILD_ROUTER: &[&str] = &["comm", "briefings"];

        // Checked FIRST: if the scan broke, every reservation would otherwise be
        // reported as stale and bury the real cause.
        assert!(
            seen.len() >= 10,
            "the scan found only {} distinct kernel segments; it has gone \
             vacuous — did the routes move out of build_router_with_modules?",
            seen.len()
        );

        let missing: Vec<_> = seen.difference(&reserved).collect();
        assert!(
            missing.is_empty(),
            "kernel route segments NOT reserved — a module could claim one and \
             panic the daemon at startup: {missing:?}"
        );
        let stale: Vec<_> = reserved
            .difference(&seen)
            .filter(|seg| !EXTRA_RESERVED_NOT_IN_BUILD_ROUTER.contains(seg))
            .collect();
        assert!(
            stale.is_empty(),
            "reserved segments the kernel no longer routes — these now REFUSE a \
             legitimate module for no reason (this is the ME-1b-b trap: delete \
             Sin90's hardcoded routes and its entry must go too): {stale:?}"
        );
    }

    #[tokio::test]
    async fn a_degraded_namespace_503s_on_root_slash_descendants_and_common_methods() {
        // The 503 must cover the namespace ROOT, its trailing slash, arbitrary
        // descendants, and every method — a degraded module that answered 404 on
        // POST would read as "no such endpoint" and send a client rewriting a
        // request that was fine.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let bad = FakeModule::with("broken", "in_process_crate", true);
        let (modules, _) = mount(&[entry(bad.clone())], tmp.path(), &hub).await;

        // Merged into the FULL kernel router, so the kernel's own fallback and the
        // nested one are both in play and we learn which wins where.
        let st = crate::server::tests::state().await;
        let token = st.token.to_string();
        let app = crate::server::build_router_with_modules(st, modules);

        for method in ["GET", "POST", "PATCH", "DELETE", "PUT", "HEAD", "OPTIONS"] {
            for path in [
                "/api/v1/broken",
                "/api/v1/broken/", // the bare trailing slash: matchit's
                // `{*rest}` does not match an empty
                // segment, so this needs its own route
                "/api/v1/broken//", // double slash -> non-empty rest
                "/api/v1/broken/ping",
                "/api/v1/broken/deep/nested/path",
                "/api/v1/broken/ping?x=1", // query strings are not part of matching
            ] {
                let r = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(path)
                            .header("authorization", format!("Bearer {token}"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    r.status(),
                    StatusCode::SERVICE_UNAVAILABLE,
                    "{method} {path}"
                );
                // HEAD carries no body by definition; every other method must
                // carry the v1 envelope so a client can tell WHY it is 503.
                if method != "HEAD" {
                    assert_eq!(
                        body_json(r).await["error"]["code"],
                        "module_unavailable",
                        "{method} {path}"
                    );
                }
            }
        }

        // The degraded namespace is still BEHIND auth — a 503 that leaked without
        // a token would be a (small) unauthenticated surface.
        let r = get(&app, "/api/v1/broken/ping").await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

        // And the module was never asked for routes: the kernel serves this 503.
        assert_eq!(bad.routes_built(), 0);

        // The kernel itself is untouched.
        let r = get(&app, "/api/v1/health").await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    /// `#[cfg(unix)]` on the whole test, not an early `return` inside it: a test
    /// that silently returns on another platform reports "passed" while proving
    /// nothing. Absent is honest; green-but-vacuous is not.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlinked_module_directory_degrades_without_opening_the_store() {
        // The contamination this whole boundary exists to prevent: two module
        // directories resolving to one place. A check, not a guarantee (an ancestor
        // symlink still passes) — but it catches the case that occurs.
        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        std::os::unix::fs::symlink(&victim, tmp.path().join("linked")).unwrap();

        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("linked");
        let (app, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;

        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("symlink"), "{why}"),
            other => panic!("a symlinked module directory must degrade, got {other:?}"),
        }
        assert!(
            m.opened().is_none(),
            "the module must not have been handed a symlinked directory"
        );
        assert_eq!(
            get(&app, "/api/v1/linked/ping").await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn a_module_that_never_asked_for_events_gets_no_sink() {
        // The capability is the HANDLE: a module that did not request events must
        // see `ctx.events() == None`, not an unusable sink.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let mut rx = hub.subscribe();
        let yaml = manifest_yaml("quiet", "in_process_crate")
            .replace("kernel_capabilities: [events]\n", "");
        let m = FakeModule::from_yaml(&yaml, false);
        let (app, reports) = mount(&[entry(m)], tmp.path(), &hub).await;

        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert!(reports[0].granted.is_empty());
        let j = body_json(get(&app, "/api/v1/quiet/ping").await).await;
        assert_eq!(j["events"], false, "no grant means no handle at all");
        assert_eq!(j["sink_module"], serde_json::Value::Null);
        assert!(rx.try_recv().is_err(), "and nothing reached the hub");
    }

    // ── T7b/ME-3e: in-process `ApprovalRequester` (judgement 18/18a) ──────

    #[tokio::test]
    async fn a_module_that_never_asked_for_approval_gets_no_requester() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("quiet2"); // manifest_yaml's default: [events] only
        let (_, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        let ctx = m.ctx().expect("routes() was called, so ctx was recorded");
        assert!(
            ctx.approval().is_none(),
            "no grant means no handle at all, same as events/memory"
        );
    }

    #[tokio::test]
    async fn a_granted_modules_requester_submits_and_queries_for_real() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = manifest_yaml("approver", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [approval]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let (_, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert_eq!(reports[0].granted, vec!["approval".to_owned()]);

        let ctx = m.ctx().expect("routes() was called, so ctx was recorded");
        let approval = ctx.approval().expect("approval was granted");

        // Judgement 18: a real submit/status round trip through the SAME
        // path the wire handler's in-process counterpart uses
        // (`PolicyApprovalBackend` → `ModuleApprovalBroker`).
        let submitted = approval
            .submit(
                agent24_protocol::ModuleApprovalKind::Advise,
                "send_email",
                Some("ops@example.com".to_owned()),
                serde_json::json!({"body": "hi"}),
            )
            .await
            .unwrap();
        assert_eq!(
            submitted.decision,
            agent24_protocol::ModuleApprovalDecision::Pending
        );
        // Judgement 18a: `kind`/`binding` are read from the record, not
        // assumed — an `Advise` result must never look like a `Gate` one.
        assert_eq!(submitted.kind, agent24_protocol::ModuleApprovalKind::Advise);
        assert!(!submitted.binding);

        let queried = approval.status(&submitted.approval_id).await.unwrap();
        assert_eq!(
            queried.decision,
            agent24_protocol::ModuleApprovalDecision::Pending
        );
        assert_eq!(queried.kind, agent24_protocol::ModuleApprovalKind::Advise);
        assert!(!queried.binding);
    }

    #[tokio::test]
    async fn a_granted_modules_gate_submission_errs_immediately_without_touching_the_broker() {
        // Judgement 8, the in-process half: `ApprovalRequester::submit(Gate,
        // ...)` returns `Err(ActionNotInClosedSet)` directly — it never even
        // reaches `ModuleApprovalBroker`, so no record is ever created.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = manifest_yaml("gater", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [approval]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let (_, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        let ctx = m.ctx().expect("routes() was called, so ctx was recorded");
        let approval = ctx.approval().expect("approval was granted");

        let err = approval
            .submit(
                agent24_protocol::ModuleApprovalKind::Gate,
                "transfer_funds",
                None,
                serde_json::json!({}),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            agent24_protocol::ApprovalRequestError::ActionNotInClosedSet
        ));
    }

    // ── T7c/ME-3e: in-process `schedule_callback` (judgement 1/11/12/16) ───

    #[tokio::test]
    async fn a_granted_modules_gate_schedule_callback_succeeds_and_canonicalizes_target() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        // Built directly (not via the `mount` helper, which swallows its own
        // throwaway broker) so this test can inspect the ACTUAL row the
        // broker persisted afterwards — a bare `validate_gate_action(...)`
        // comparison alone would pass even if `PolicyApprovalBackend`
        // silently stored the module's raw, uncanonicalized string instead
        // of the canonicalized one (Codex review, criterion 16).
        let broker = test_approval_broker(&hub).await;
        let yaml = manifest_yaml("gater2", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [approval]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let (_, reports, _) = mount_all(
            &[entry(m.clone())],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Err("no process host in this test"),
            &broker,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        let ctx = m.ctx().expect("routes() was called, so ctx was recorded");
        let approval = ctx.approval().expect("approval was granted");

        let raw_target = "2026-01-01T08:00:00.5+08:00"; // epoch-equal to 2026-01-01T00:00:00Z
        let submitted = approval
            .submit(
                agent24_protocol::ModuleApprovalKind::Gate,
                "schedule_callback",
                Some(raw_target.to_owned()),
                serde_json::json!({}),
            )
            .await
            .unwrap();
        assert_eq!(
            submitted.decision,
            agent24_protocol::ModuleApprovalDecision::Pending
        );
        assert!(
            submitted.binding,
            "a Gate row must be binding (judgement 11)"
        );
        assert_eq!(submitted.executed_at, None);

        // Judgement 16: fetch the row the broker ACTUALLY persisted and
        // assert its stored `target` — not just the validator's return
        // value in isolation — equals the canonicalized form, proving
        // `PolicyApprovalBackend` really did replace the module's raw
        // string with `CanonicalGateAction.target` before writing it.
        let stored = broker
            .get(&submitted.approval_id)
            .await
            .unwrap()
            .expect("the row PolicyApprovalBackend inserted must be readable back");
        assert_eq!(
            stored.target.as_deref(),
            Some("2026-01-01T00:00:00Z"),
            "the STORED target must be the canonicalized form, not the module's raw string"
        );
    }

    #[tokio::test]
    async fn a_granted_modules_gate_schedule_callback_without_a_target_is_invalid_target() {
        // Judgement 12, in-process half: missing `target` is `InvalidTarget`,
        // never `ActionNotInClosedSet` — the action IS in the closed set.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = manifest_yaml("gater3", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [approval]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let (_, reports) = mount(&[entry(m.clone())], tmp.path(), &hub).await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        let ctx = m.ctx().expect("routes() was called, so ctx was recorded");
        let approval = ctx.approval().expect("approval was granted");

        let err = approval
            .submit(
                agent24_protocol::ModuleApprovalKind::Gate,
                "schedule_callback",
                None,
                serde_json::json!({}),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            agent24_protocol::ApprovalRequestError::InvalidTarget(_)
        ));
    }

    // ---------- F1: memory partitions handed out by the MOUNTER ----------

    struct DenyMemory;
    impl crate::authz::Authorizer for DenyMemory {
        fn decide(&self, req: &crate::authz::AccessRequest<'_>) -> crate::authz::Decision {
            assert!(matches!(req.actor, crate::authz::Actor::User("alice")));
            assert!(req.module.starts_with("denied"));
            assert_eq!(
                req.space,
                &crate::os_memory::SpaceId::module_private(req.module)
            );
            assert!(matches!(req.op, crate::authz::Op::Write));
            assert!(req.scope.is_none());
            crate::authz::Decision {
                allow: false,
                reason: "test denial",
            }
        }
    }

    #[tokio::test]
    async fn authz_deny_withholds_in_process_memory_before_recording() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        let mut lease = MemoryLease::open("alice", kv).await.unwrap();
        lease.authorizer = Arc::new(DenyMemory);
        let yaml = manifest_yaml("denied", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [memory]",
        );
        let module = FakeModule::from_yaml(&yaml, false);
        let (_, reports, partitions) = mount_all(
            &[entry(module.clone())],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert!(module.ctx().unwrap().memory().is_none());
        assert!(!reports[0].granted.contains(&"memory".to_owned()));
        assert!(partitions.partitions().is_empty());
        assert!(
            crate::os_memory::OsMemoryCatalog::durable_for_org(&lease.kv, &lease.org)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn authz_deny_withholds_oop_memory_before_recording_or_offering() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let probe_module = PACKAGE_MODULE.replace(
            "f.readline()\nwhile f.readline():\n    pass",
            "init_resp = json.loads(f.readline())\nwith open('probe.json.tmp', 'w') as out: json.dump(init_resp.get('result', {}).get('offer', {}), out)\nos.replace('probe.json.tmp', 'probe.json')\nwhile f.readline():\n    pass",
        );
        write_package_with(&packages, "denied-oop", "[memory]", &probe_module);
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open(&tmp.path().join("mem.db"))
            .await
            .unwrap();
        let mut lease = MemoryLease::open("alice", kv).await.unwrap();
        lease.authorizer = Arc::new(DenyMemory);
        let (_, reports, partitions) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "{:?}",
            reports[0]
        );
        let probe_path = packages.join("denied-oop").join("probe.json");
        let offer: serde_json::Value =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Ok(bytes) = std::fs::read(&probe_path) {
                        break serde_json::from_slice(&bytes).unwrap();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("OOP module writes initialize offer probe");
        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
        let memory_was_offered = offer["provides"]
            .as_array()
            .expect("initialize offer contains a provides array")
            .iter()
            .any(|p| p.as_str().unwrap().starts_with("_a24/memory/"));
        assert!(!memory_was_offered, "OOP offer: {offer}");
        assert!(!reports[0].granted.contains(&"memory".to_owned()));
        assert!(partitions.partitions().is_empty());
        assert!(
            crate::os_memory::OsMemoryCatalog::durable_for_org(&lease.kv, &lease.org)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_mounter_lends_each_module_its_own_memory_partition() {
        // The unit tests in `os_memory` prove two handles are isolated. This proves
        // the MOUNTER actually hands out such handles — that the capability is
        // wired, keyed per module, and recorded in the catalog.
        use agent24_domain::memory::Remember;

        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        let lease = MemoryLease::open("alice", kv.clone()).await.unwrap();

        // Both modules ask for memory in their manifests.
        let want_mem = |name: &str| {
            let yaml = manifest_yaml(name, "in_process_crate").replace(
                "kernel_capabilities: [events]",
                "kernel_capabilities: [memory]",
            );
            FakeModule::from_yaml(&yaml, false)
        };
        let a = want_mem("alpha");
        let b = want_mem("beta");
        let (_, reports, partitions) = mount_all(
            &[entry(a.clone()), entry(b.clone())],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert!(reports.iter().all(|r| r.outcome == MountOutcome::Mounted));
        assert!(
            reports
                .iter()
                .all(|r| r.granted == vec!["memory".to_owned()])
        );

        // Two partitions, recorded — so a future export/erase path has a list
        // rather than a prefix match over keys containing NUL.
        assert_eq!(partitions.partitions().len(), 2);
        // From the DURABLE table, which is what a later export/erase path reads —
        // not from this run's inventory, which cannot see a disabled or renamed
        // module's leftovers.
        let rows = crate::os_memory::OsMemoryCatalog::durable_for_org(&lease.kv, &lease.org)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_ne!(
            rows[0].owner_key, rows[1].owner_key,
            "one partition per module, not per user"
        );

        // And the handles the mounter actually built are isolated from each other.
        let ctx_a = a.ctx().unwrap();
        let ctx_b = b.ctx().unwrap();
        let ma = ctx_a.memory().unwrap();
        let mb = ctx_b.memory().unwrap();
        ma.remember(Remember::new("note", serde_json::Map::new()))
            .await
            .unwrap();
        assert_eq!(ma.recent(10).await.unwrap().len(), 1);
        assert!(
            mb.recent(10).await.unwrap().is_empty(),
            "the other module must see nothing the mounter gave the first one"
        );
    }

    #[tokio::test]
    async fn a_module_that_did_not_ask_for_memory_gets_no_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        let lease = MemoryLease::open("alice", kv).await.unwrap();
        // `manifest_yaml` asks for events only.
        let m = FakeModule::new("quiet");
        let (_, reports, partitions) = mount_all(
            &[entry(m.clone())],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert!(m.ctx().unwrap().memory().is_none());
        assert!(
            partitions.partitions().is_empty(),
            "and no partition was recorded for a module that never got one"
        );
        assert!(
            !reports[0].granted.contains(&"memory".to_owned()),
            "and the report must not claim a capability the module does not hold"
        );
    }

    #[tokio::test]
    async fn no_memory_base_means_no_handle_rather_than_a_broken_one() {
        // A daemon whose memory base failed to open lends nothing. The alternative
        // — a handle that errors on every call — would make every module carry a
        // failure path for a capability it was told it had.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = manifest_yaml("hungry", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [memory]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let (_, reports, partitions) = mount_all(
            &[entry(m.clone())],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted, "it still mounts");
        assert!(m.ctx().unwrap().memory().is_none());
        assert!(partitions.partitions().is_empty());
        assert!(
            !reports[0].granted.contains(&"memory".to_owned()),
            "a module that asked for memory and got none must not be REPORTED as \
             holding it — `granted` names what a live module holds (#134)"
        );
    }

    #[tokio::test]
    async fn a_partition_that_cannot_be_recorded_is_not_lent() {
        // The precondition, end to end. Lending a partition the catalog could not
        // record creates rows under a NUL-containing owner key that no later
        // export, erase or key-version migration can attribute to anyone.
        //
        // The failure is provoked the way it could really happen: the durable row
        // for this module's key already exists, recorded against a DIFFERENT
        // identity, so `record_os_partition` refuses to re-attribute it.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        let yaml = manifest_yaml("hungry", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [memory]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        // Resolved here so the poisoned row is recorded against the SAME org the
        // lease will resolve a moment later — otherwise the mount would derive a
        // different key and sail past the conflict this test exists to provoke.
        let org =
            crate::os_memory::OrgId::from_store(kv.ensure_org_for_user("alice").await.unwrap());
        let key = crate::os_memory::partition_key(
            &org,
            &crate::os_memory::SpaceId::module_private("hungry"),
        );
        kv.record_os_partition(agent24_memory::OsPartitionIdentity {
            owner_key: &key,
            key_version: "v0-from-an-older-kernel",
            org_id: org.as_str(),
            space_id: "os:hungry",
            user: "alice",
            module: "hungry",
        })
        .await
        .unwrap();

        let lease = MemoryLease::open("alice", kv).await.unwrap();
        let (_, reports, partitions) = mount_all(
            &[entry(m.clone())],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        // It still mounts — a bookkeeping failure must not take down a module's
        // HTTP surface — but without the capability, and saying so.
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert!(
            m.ctx().unwrap().memory().is_none(),
            "no handle, rather than one writing rows nothing can attribute"
        );
        assert!(!reports[0].granted.contains(&"memory".to_owned()));
        assert!(partitions.partitions().is_empty());
    }

    // ---------- T8.5c-W-mount: OOP memory entitlement (C1/C2/H1/H3/M2) ----------

    #[tokio::test]
    async fn memory_grant_name_reflects_only_whether_a_real_handle_exists() {
        // §5.3 unit-level judgement: the rule both `granted_names`/`provides`
        // filtering in `mount_package` rely on, in isolation from any mount.
        assert_eq!(
            crate::os_memory::memory_grant_name(&crate::os_memory::MemoryEntitlement::NONE),
            None
        );
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        let with_handle = crate::os_memory::build_private_memory_entitlement(Some((
            Arc::new(crate::os_memory::OsScopedMemory::new(
                &crate::os_memory::OsMemoryPartition {
                    key: "k".to_owned(),
                    org: crate::os_memory::OrgId::from_store("org"),
                    space: crate::os_memory::SpaceId::module_private("m"),
                    user: "alice".to_owned(),
                    module: "m".to_owned(),
                },
                &kv,
            )),
            Arc::new(tokio::sync::Semaphore::new(4)),
        )));
        assert_eq!(
            crate::os_memory::memory_grant_name(&with_handle),
            Some("memory")
        );
    }

    #[tokio::test]
    async fn build_private_memory_entitlement_preserves_admission_and_creates_a_fresh_limiter() {
        // §4.1/§7.1 judgement 4, unit level: given the same admission `Arc`
        // twice, the function must hand it back unchanged (not clone into a
        // new object) — and must build a NEW `RateLimiter` every call, never
        // a daemon-level singleton.
        let admission = Arc::new(tokio::sync::Semaphore::new(4));
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        let a = crate::os_memory::build_private_memory_entitlement(Some((
            Arc::new(crate::os_memory::OsScopedMemory::new(
                &crate::os_memory::OsMemoryPartition {
                    key: "k-a".to_owned(),
                    org: crate::os_memory::OrgId::from_store("org"),
                    space: crate::os_memory::SpaceId::module_private("a"),
                    user: "alice".to_owned(),
                    module: "a".to_owned(),
                },
                &kv,
            )),
            admission.clone(),
        )));
        let b = crate::os_memory::build_private_memory_entitlement(Some((
            Arc::new(crate::os_memory::OsScopedMemory::new(
                &crate::os_memory::OsMemoryPartition {
                    key: "k-b".to_owned(),
                    org: crate::os_memory::OrgId::from_store("org"),
                    space: crate::os_memory::SpaceId::module_private("b"),
                    user: "alice".to_owned(),
                    module: "b".to_owned(),
                },
                &kv,
            )),
            admission.clone(),
        )));
        let ha = a.private_handle().unwrap();
        let hb = b.private_handle().unwrap();
        assert!(
            Arc::ptr_eq(&ha.admission, &hb.admission),
            "the same admission Arc handed in twice must come back unchanged"
        );
        assert!(
            !Arc::ptr_eq(&ha.limiter, &hb.limiter),
            "each call must build its OWN RateLimiter, never share a daemon-level one"
        );
    }

    #[test]
    fn two_modules_rate_limiters_are_behaviourally_isolated_not_just_different_pointers() {
        // §7.1 judgement 4's negative control: a pointer-inequality check alone
        // cannot rule out two `RateLimiter`s sharing internal state. This drains
        // module A's limiter to empty and asserts module B's is unaffected —
        // using `RateLimiter::with_clock` with a clock that never advances, so
        // the number of calls needed to exhaust the budget is a constant, not a
        // race against real refill (same pattern as `os_memory_page`'s
        // `frozen_limiter`).
        struct FrozenClock(std::time::Instant);
        impl crate::events_emit::Clock for FrozenClock {
            fn now(&self) -> std::time::Instant {
                self.0
            }
        }
        let frozen = std::time::Instant::now();
        let a =
            crate::events_emit::RateLimiter::with_clock(1.0, 0.0, Arc::new(FrozenClock(frozen)));
        let b =
            crate::events_emit::RateLimiter::with_clock(1.0, 0.0, Arc::new(FrozenClock(frozen)));
        assert!(a.try_acquire(), "A's first call spends its only token");
        assert!(
            !a.try_acquire(),
            "A must now be exhausted (frozen clock: no refill)"
        );
        assert!(
            b.try_acquire(),
            "B must be a completely separate budget, unaffected by A's exhaustion"
        );
    }

    #[tokio::test]
    async fn a_file_backed_kv_stores_real_oop_admission_permit_count_is_exactly_max_minus_one() {
        // §7.1 judgement 4, Low fix (round 4): the permit count must come from
        // a REAL `KvStore::open`, not from re-deriving the same formula the
        // test would also use to construct a fake — that would only prove the
        // test agrees with itself, not that `KvStore::open` computed it right.
        let tmp = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&tmp.path().join("m.db"))
            .await
            .unwrap();
        let admission = kv.oop_admission().expect("file-backed must have admission");
        assert_eq!(
            admission.available_permits(),
            (agent24_memory::KVSTORE_MAX_CONNECTIONS - 1) as usize
        );
        assert!(
            agent24_memory::KvStore::open_memory()
                .await
                .unwrap()
                .oop_admission()
                .is_none(),
            "ephemeral must never construct an admission permit, not even a zero-capacity one"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oop_module_that_asks_for_memory_is_granted_it_over_a_file_backed_lease() {
        // ★ C1 positive judgement, integration level: a REAL out-of-process
        // package, a REAL supervisor start, a file-backed (non-ephemeral)
        // lease. Whether `Offer` itself carries the value over the real
        // handshake is T8.5c-W-wire's job (§3.3's acceptance gap) — this
        // proves the mount layer's own return values (`MountReport`,
        // `OsMemoryCatalog`) are correct.
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package_with(&packages, "hungry-oop", "[memory]", PACKAGE_MODULE);
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open(&tmp.path().join("mem.db"))
            .await
            .unwrap();
        let lease = MemoryLease::open("alice", kv).await.unwrap();
        let (_, reports, partitions) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "{:?}",
            reports[0]
        );
        assert_eq!(reports[0].granted, vec!["memory".to_owned()]);
        assert_eq!(
            partitions.partitions().len(),
            1,
            "a real successful mount must confirm the partition (mark_mounted), \
             not just record it (ensure_recorded)"
        );

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oop_module_whose_partition_cannot_be_recorded_mounts_without_memory() {
        // C1's negative control, integration level, provoked the way it could
        // really happen (like `a_partition_that_cannot_be_recorded_is_not_lent`
        // above, but through the OOP path): the durable identity row already
        // exists under a DIFFERENT identity, so `ensure_recorded` refuses it.
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package_with(&packages, "hungry-oop", "[memory]", PACKAGE_MODULE);
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open(&tmp.path().join("mem.db"))
            .await
            .unwrap();
        let org =
            crate::os_memory::OrgId::from_store(kv.ensure_org_for_user("alice").await.unwrap());
        let key = crate::os_memory::partition_key(
            &org,
            &crate::os_memory::SpaceId::module_private("hungry-oop"),
        );
        kv.record_os_partition(agent24_memory::OsPartitionIdentity {
            owner_key: &key,
            key_version: "v0-from-an-older-kernel",
            org_id: org.as_str(),
            space_id: "os:hungry-oop",
            user: "alice",
            module: "hungry-oop",
        })
        .await
        .unwrap();
        let lease = MemoryLease::open("alice", kv).await.unwrap();
        let (_, reports, partitions) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "a bookkeeping failure must not take down the module's process"
        );
        assert!(!reports[0].granted.contains(&"memory".to_owned()));
        assert!(partitions.partitions().is_empty());

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ephemeral_withholds_oop_memory_but_not_in_process_memory() {
        // ★ C2 boundary judgement: ephemeral withholds the OOP capability
        // (no admission budget to offer — decision 4) while an in-process
        // module under the SAME lease is completely unaffected (positive
        // control — proves this is an admission-budget boundary, not
        // ephemeral turning memory off altogether).
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package_with(&packages, "hungry-oop", "[memory]", PACKAGE_MODULE);
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        let kv = agent24_memory::KvStore::open_memory().await.unwrap();
        assert!(
            kv.oop_admission().is_none(),
            "sanity: the ephemeral pool must never carry an admission permit"
        );
        let lease = MemoryLease::open("alice", kv).await.unwrap();

        let in_process_wants_memory = {
            let yaml = manifest_yaml("hungry-in-process", "in_process_crate").replace(
                "kernel_capabilities: [events]",
                "kernel_capabilities: [memory]",
            );
            FakeModule::from_yaml(&yaml, false)
        };
        let mut catalogue = discovered(&packages);
        catalogue.push(entry(in_process_wants_memory.clone()));

        let (_, reports, _) = mount_all(
            &catalogue,
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            Some(&lease),
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        let oop_report = reports.iter().find(|r| r.name == "hungry-oop").unwrap();
        assert_eq!(oop_report.outcome, MountOutcome::Mounted);
        assert!(
            !oop_report.granted.contains(&"memory".to_owned()),
            "ephemeral must withhold the OOP memory capability"
        );
        assert!(
            in_process_wants_memory.ctx().unwrap().memory().is_some(),
            "ephemeral must NOT withhold in-process memory — only the OOP \
             admission budget is absent, decision 4's whole point"
        );

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    // ---------- ME-2: the registry ----------

    fn config_from(json: &str) -> crate::os_config::OsConfig {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("os.json");
        std::fs::write(&p, json).unwrap();
        crate::os_config::OsConfig::load(&p).unwrap()
    }

    #[tokio::test]
    async fn a_disabled_module_503s_instead_of_vanishing() {
        // 503 with a DISTINCT code, not 404: "you turned this off" and "no such
        // feature" send an operator to different places, and only one is true.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("offswitch");
        let cfg = config_from(r#"{"domainOs": {"offswitch": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &[entry(m.clone())],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        // Nothing module-side ran: no store opened, no routes built, no directory.
        assert!(m.opened().is_none());
        assert_eq!(m.routes_built(), 0);
        assert!(!tmp.path().join("offswitch").exists());

        for method in ["GET", "POST", "PATCH", "DELETE", "HEAD"] {
            for path in [
                "/api/v1/offswitch",
                "/api/v1/offswitch/",
                "/api/v1/offswitch/ping",
                "/api/v1/offswitch/deep/path",
            ] {
                let r = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    r.status(),
                    StatusCode::SERVICE_UNAVAILABLE,
                    "{method} {path}"
                );
                if method != "HEAD" {
                    assert_eq!(
                        body_json(r).await["error"]["code"],
                        "module_disabled",
                        "{method} {path}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn a_disabled_namespace_is_still_behind_kernel_auth() {
        // Merged into the REAL kernel router: a 503 that leaked without a token
        // would be a (small) unauthenticated surface, and it is the kind of thing
        // that only shows up once the pieces are assembled.
        let st = crate::server::tests::state().await;
        let token = st.token.to_string();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config_from(r#"{"domainOs": {"offswitch": {"enabled": false}}}"#);
        let (modules, _, _) = mount_all(
            &[entry(FakeModule::new("offswitch"))],
            tmp.path(),
            &st.events,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&st.events).await,
            test_callback_deps().await,
        )
        .await;
        let app = crate::server::build_router_with_modules(st, modules);

        assert_eq!(
            get(&app, "/api/v1/offswitch/ping").await.status(),
            StatusCode::UNAUTHORIZED
        );
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/offswitch/ping")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_json(r).await["error"]["code"], "module_disabled");
        // And the kernel is untouched.
        assert_eq!(get(&app, "/api/v1/health").await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_disabled_module_still_holds_its_name() {
        // Otherwise switching Sin90 off would let a second module quietly take the
        // `sin90` namespace — and its data directory.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let off = FakeModule::new("shared");
        let squatter = FakeModule::new("shared");
        let cfg = config_from(r#"{"domainOs": {"shared": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &[entry(off), entry(squatter.clone())],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        assert!(matches!(reports[1].outcome, MountOutcome::Refused(_)));
        assert_eq!(squatter.routes_built(), 0);
        // The namespace answers "disabled", not the squatter's routes.
        assert_eq!(
            body_json(get(&app, "/api/v1/shared/ping").await).await["error"]["code"],
            "module_disabled"
        );
    }

    #[tokio::test]
    async fn a_registry_error_degrades_every_admissible_module_rather_than_hiding_them() {
        // Three candidate behaviours, and only one is both safe and legible:
        //   - fall back to defaults  → MOUNTS something the user disabled;
        //   - mount nothing          → 404, which reads as "this feature is gone"
        //                              and sends the user looking in the wrong place;
        //   - degrade every module   → 503 that names the config. ← this one.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let a = FakeModule::new("alpha");
        let b = FakeModule::new("beta");
        let (app, reports, _) = mount_all(
            &[entry(a.clone()), entry(b.clone())],
            tmp.path(),
            &hub,
            Err("os.json is not valid: expected value at line 1"),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports.len(), 2);
        for r in &reports {
            match &r.outcome {
                MountOutcome::Degraded(why) => assert!(why.contains("os.json"), "{why}"),
                other => panic!("expected Degraded, got {other:?}"),
            }
        }
        // Nothing module-side ran, and no directories were made: we do not know
        // which of these the user wanted, so we touch none of them.
        assert!(a.opened().is_none() && b.opened().is_none());
        assert_eq!(a.routes_built() + b.routes_built(), 0);
        assert!(!tmp.path().join("alpha").exists());
        assert!(!tmp.path().join("beta").exists());
        assert!(
            reports
                .iter()
                .all(|r| r.resources == ResourceStatus::NotChecked),
            "a module that never ran has no resource facts"
        );

        // The namespaces answer 503 — and with a code that points at the CONFIG,
        // not at the modules, which are fine. Sending an operator to debug a module
        // over a JSON typo would waste their time.
        for path in ["/api/v1/alpha/ping", "/api/v1/beta/", "/api/v1/beta"] {
            let r = get(&app, path).await;
            assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
            let j = body_json(r).await;
            assert_eq!(j["error"]["code"], "registry_invalid", "{path}");
            assert!(
                j["error"]["message"].as_str().unwrap().contains("os.json"),
                "the wire must name the config, not just the log: {j}"
            );
        }
    }

    #[tokio::test]
    async fn a_module_whose_store_failed_reports_no_resource_facts() {
        // The check used to run before `open_store`, so a module that then failed
        // still carried `MissingModels` — and the startup log said "it is mounted"
        // about something that was not.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = format!(
            "{}requires_models: [absent-model]\n",
            manifest_yaml("broken", "in_process_crate")
        );
        let m = FakeModule::from_yaml(&yaml, true);
        let (_, reports, _) = mount_all(
            &[entry(m)],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &TestModels(Ok(vec!["something-else".to_owned()])),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert!(matches!(reports[0].outcome, MountOutcome::Degraded(_)));
        assert_eq!(
            reports[0].resources,
            ResourceStatus::NotChecked,
            "a module that never came up must not be reported as missing a model"
        );
    }

    #[tokio::test]
    async fn a_typod_disable_is_harmless_under_deny_by_default() {
        // The danger only exists when unlisted means ENABLED. Under an allow-list a
        // misspelled name leaves the real module unlisted and therefore already
        // off — the user's intent is satisfied, and failing the whole registry over
        // a harmless tombstone would be worse than the bug.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(
            r#"{"default": "disabled",
                "domainOs": {"sin09": {"enabled": false}, "sin90": {"enabled": true}}}"#,
        );
        let (app, reports, _) = mount_all(
            &[entry(FakeModule::new("sin90"))],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "a stale entry must not take the whole registry down here"
        );
        assert_eq!(
            get(&app, "/api/v1/sin90/ping").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_module_absent_from_the_config_is_enabled() {
        // The upgrade path. Defaulting to disabled would switch Sin90 off for every
        // existing user the moment os.json was introduced.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        // `someone-else` is a REAL module here, so disabling it is a legitimate
        // config rather than the typo case guarded above.
        let cfg = config_from(r#"{"domainOs": {"someone-else": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &[
                entry(FakeModule::new("newcomer")),
                entry(FakeModule::new("someone-else")),
            ],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "a module the file never mentions runs"
        );
        assert_eq!(reports[1].outcome, MountOutcome::Disabled);
        assert_eq!(
            get(&app, "/api/v1/newcomer/ping").await.status(),
            StatusCode::OK
        );
    }

    /// Catalogue entries plus integrity refusals, the same split `serve` makes.
    fn discover_pass(
        packages: &Path,
    ) -> (Vec<Installed>, Vec<agent24_os_packages::discovery::Refused>) {
        let scan = agent24_os_packages::test_support::scan(
            packages,
            &tokio_util::sync::CancellationToken::new(),
        );
        let catalogue = scan
            .found
            .into_iter()
            .map(|d| Installed {
                name: d.manifest.name().to_owned(),
                version: d.manifest.version().to_owned(),
                build: Build::Package(Box::new(Package {
                    manifest: d.manifest,
                    dir: d.dir,
                    digest: d.digest,
                    signing_team: None,
                    market: None,
                    first_party: Default::default(),
                    dev: false,
                })),
            })
            .collect();
        let refusals = scan
            .refused
            .into_iter()
            .filter(|refused| refused.integrity.is_some() && refused.dir.as_path() != packages)
            .collect();
        (catalogue, refusals)
    }

    fn write_unsealed_package(packages: &Path, name: &str) {
        let dir = packages.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("domain-os.yml"),
            format!(
                "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                 event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                 kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                 spawn:\n  command: bin/launch\n"
            ),
        )
        .unwrap();
    }

    async fn mount_refused(
        catalogue: &[Installed],
        refusals: &[agent24_os_packages::discovery::Refused],
        root: &Path,
        cfg: &crate::os_config::OsConfig,
        host: std::result::Result<&ProcessHost, &str>,
    ) -> (Router, Vec<MountReport>) {
        let hub = crate::events::EventsHub::default();
        let (app, reports, _) = mount_all_with_refusals(
            catalogue,
            root,
            &hub,
            Ok(cfg),
            &no_models(),
            None,
            host,
            &test_approval_broker(&hub).await,
            refusals,
            &crate::component_manifest::identity_directory(),
            test_callback_deps().await,
            None,
        )
        .await;
        (app, reports)
    }

    async fn wait_hello(app: &Router, name: &str) -> String {
        let uri = format!("/api/v1/{name}/hi");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let res = get(app, &uri).await;
            if res.status() == StatusCode::OK {
                let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{name} never served; last status {}",
                res.status()
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    fn reports_for_os(
        mounted: &[MountReport],
        refusals: &[agent24_os_packages::discovery::Refused],
    ) -> Vec<MountReport> {
        let mut shown = mounted.to_vec();
        shown.extend(integrity_refusal_reports(refusals, mounted));
        shown
    }

    /// B1. A parseable package with no integrity manifest can be disabled.
    /// The next mount keeps the registry usable and the healthy sibling
    /// serving. Dropping the refusal id from `registry_provided_names` turns
    /// `pkgy` into `Degraded` and this assertion red.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabling_a_refused_package_leaves_the_sibling_serving_after_remount() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "pkgy");
        write_unsealed_package(&packages, "pkgx");
        let (catalogue, refusals) = discover_pass(&packages);
        assert_eq!(catalogue.len(), 1);
        assert_eq!(catalogue[0].name, "pkgy");
        let mut existing = Vec::new();
        for entry in &catalogue {
            existing.push(MountReport {
                name: entry.name.clone(),
                namespace: String::new(),
                version: String::new(),
                enabled_at_start: None,
                outcome: MountOutcome::Mounted,
                granted: Vec::new(),
                resources: ResourceStatus::NotChecked,
                d9: None,
            });
        }
        let refused_rows = integrity_refusal_reports(&refusals, &existing);
        assert_eq!(refused_rows.len(), 1, "{refused_rows:?}");
        assert_eq!(refused_rows[0].name, "pkgx");

        let mut state = crate::server::tests::state().await;
        state.os_reports = std::sync::Arc::new({
            let mut rows = existing;
            rows.extend(refused_rows);
            rows
        });
        let path = tmp.path().join("os.json");
        let response = crate::os_routes::patch_os_at(
            axum::extract::State(state.clone()),
            axum::extract::Path("pkgx".to_owned()),
            Request::builder()
                .method("PATCH")
                .uri("/api/v1/os/pkgx")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"enabled": false}"#))
                .unwrap(),
            Some(path.clone()),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{:?}",
            body_json(response).await
        );
        let cfg = crate::os_config::OsConfig::load(&path).unwrap();
        assert!(!cfg.is_enabled("pkgx"));

        let host = test_host(tmp.path());
        let (app, reports) = mount_refused(
            &catalogue,
            &refusals,
            &tmp.path().join("os"),
            &cfg,
            Ok(&host),
        )
        .await;
        assert!(
            matches!(
                reports
                    .iter()
                    .find(|r| r.name == "pkgy")
                    .map(|r| &r.outcome),
                Some(MountOutcome::Mounted)
            ),
            "disabling the refused package must not degrade pkgy: {reports:?}"
        );
        assert_eq!(wait_hello(&app, "pkgy").await, "hello from pkgy");

        state.os_reports = std::sync::Arc::new(reports_for_os(&reports, &refusals));
        let listed = body_json(crate::os_routes::render_at(&state, Some(path))).await;
        assert!(
            listed.get("registry_error").is_none(),
            "/os must agree with the mount: {listed}"
        );
        for supervised in host.supervisors.close().running {
            supervised.handle.stop().await.expect("a clean stop");
        }
    }

    /// B1, the upgrade path. os.json already disables the old package, and
    /// this build refuses it for a missing integrity manifest. Startup must
    /// stay Ok. The same omission in `registry_provided_names` degrades pkgy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_package_disabled_before_upgrade_does_not_degrade_startup() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "pkgy");
        write_unsealed_package(&packages, "pkgx");
        let (catalogue, refusals) = discover_pass(&packages);
        let path = tmp.path().join("os.json");
        crate::os_config::OsConfig::set_enabled(&path, "pkgx", false).unwrap();
        let cfg = crate::os_config::OsConfig::load(&path).unwrap();
        let host = test_host(tmp.path());
        let (app, reports) = mount_refused(
            &catalogue,
            &refusals,
            &tmp.path().join("os"),
            &cfg,
            Ok(&host),
        )
        .await;
        assert!(
            matches!(
                reports
                    .iter()
                    .find(|r| r.name == "pkgy")
                    .map(|r| &r.outcome),
                Some(MountOutcome::Mounted)
            ),
            "a pre-existing disable of the refused package must not degrade pkgy: {reports:?}"
        );
        assert_eq!(wait_hello(&app, "pkgy").await, "hello from pkgy");
        let mut state = crate::server::tests::state().await;
        state.os_reports = std::sync::Arc::new(reports_for_os(&reports, &refusals));
        let listed = body_json(crate::os_routes::render_at(&state, Some(path))).await;
        assert!(
            listed.get("registry_error").is_none(),
            "/os must agree with startup: {listed}"
        );
        for supervised in host.supervisors.close().running {
            supervised.handle.stop().await.expect("a clean stop");
        }
    }

    /// A manifest that does not parse is shown as `dir-*`. Disabling that
    /// id is still a legal config. Counting only declared names leaves this
    /// red: the sibling degrades.
    #[tokio::test]
    async fn disabling_a_dir_identity_refusal_does_not_degrade_the_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        let dir = packages.join("oldpkg");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("domain-os.yml"), "name: [\n").unwrap();
        let (_found, refusals) = discover_pass(&packages);
        let rows = integrity_refusal_reports(&refusals, &[]);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(
            rows[0].name.starts_with("dir-"),
            "an unparseable manifest must not keep a declared name: {}",
            rows[0].name
        );
        let cfg = config_from(&format!(
            r#"{{"domainOs": {{"{}": {{"enabled": false}}}}}}"#,
            rows[0].name
        ));
        let hub = crate::events::EventsHub::default();
        let (app, reports, _) = mount_all_with_refusals(
            &[entry(FakeModule::new("pkgy"))],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            &refusals,
            &crate::component_manifest::identity_directory(),
            test_callback_deps().await,
            None,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "disabling {} must not degrade pkgy",
            rows[0].name
        );
        assert_eq!(
            get(&app, "/api/v1/pkgy/ping").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_typod_disable_does_not_leave_the_real_module_running() {
        // `sin09: false` is indistinguishable from a working config, and the module
        // the user meant to switch off keeps serving. That is the same
        // "a mistake silently keeps something on" failure that justifies rejecting
        // malformed JSON, so it gets the same answer: everything 503s, naming the
        // bad entry. An unknown ENABLED entry stays a warning — it asks for
        // something absent and nothing happens.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let real = FakeModule::new("sin90");
        let cfg = config_from(r#"{"domainOs": {"sin09": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &[entry(real.clone())],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        match &reports[0].outcome {
            MountOutcome::Degraded(why) => assert!(why.contains("sin09"), "{why}"),
            other => panic!("a typo'd disable must not leave it Mounted, got {other:?}"),
        }
        assert_eq!(
            get(&app, "/api/v1/sin90/ping").await.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "the module the user MEANT to disable must not still be serving"
        );
        assert_eq!(real.routes_built(), 0);

        // The harmless half: an unknown ENABLED entry changes nothing.
        let ok_cfg = config_from(r#"{"domainOs": {"sin09": {"enabled": true}}}"#);
        let (app, reports, _) = mount_all(
            &[entry(FakeModule::new("sin90"))],
            tmp.path(),
            &hub,
            Ok(&ok_cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert_eq!(
            get(&app, "/api/v1/sin90/ping").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn deny_by_default_runs_only_what_is_listed() {
        // Listing today's modules as false cannot protect a user from one a future
        // build adds — and ME-3 makes that a real exposure. An allow-list has to be
        // expressible.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let cfg =
            config_from(r#"{"default": "disabled", "domainOs": {"wanted": {"enabled": true}}}"#);
        let (app, reports, _) = mount_all(
            &[
                entry(FakeModule::new("wanted")),
                entry(FakeModule::new("unlisted")),
            ],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert_eq!(
            reports[1].outcome,
            MountOutcome::Disabled,
            "an unlisted module must NOT run under deny-by-default"
        );
        assert_eq!(
            get(&app, "/api/v1/wanted/ping").await.status(),
            StatusCode::OK
        );
        assert_eq!(
            body_json(get(&app, "/api/v1/unlisted/ping").await).await["error"]["code"],
            "module_disabled"
        );
    }

    #[tokio::test]
    async fn identity_admission_beats_disabled_but_manifest_admission_cannot() {
        // There are TWO kinds of admission, and only one can run before the user's
        // switch:
        //
        // - IDENTITY admission (duplicate name, kernel-reserved name) needs only
        //   the catalogue, so it runs first and beats `disabled`. Otherwise a module
        //   named `health` would report Disabled while `/api/v1/health` answered
        //   200 — two truths at once — and re-enabling it would fail in a way the
        //   earlier report gave no hint of.
        // - MANIFEST admission (the out-of-process transport) needs the manifest,
        //   which needs CONSTRUCTION. A disabled module is deliberately never
        //   constructed — that is what lets a user switch off a module whose
        //   constructor is breaking the daemon — so its transport is simply not
        //   known yet, and `Disabled` is the truthful report: the reason it is not
        //   running is the user's own setting. It is refused the moment it is
        //   enabled, which `an_out_of_process_manifest_is_refused_not_half_mounted`
        //   covers.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(
            r#"{"domainOs": {"health": {"enabled": false}, "remote": {"enabled": false}}}"#,
        );
        let (_, reports, _) = mount_all(
            &[
                entry(FakeModule::new("health")),
                entry(FakeModule::with("remote", "out_of_process_provider", false)),
            ],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert!(
            matches!(reports[0].outcome, MountOutcome::Refused(_)),
            "a kernel-reserved NAME is knowable without constructing, so it is \
             refused even when disabled; got {:?}",
            reports[0].outcome
        );
        assert_eq!(
            reports[1].outcome,
            MountOutcome::Disabled,
            "an out-of-process TRANSPORT is only knowable from the manifest, which \
             a disabled module is never constructed to provide"
        );
        for r in &reports {
            assert_eq!(
                r.resources,
                ResourceStatus::NotChecked,
                "a module that never ran has no resource facts"
            );
            assert!(
                r.granted.is_empty(),
                "nor any capability facts — its manifest was never read"
            );
        }
    }

    #[tokio::test]
    async fn a_disabled_module_is_never_constructed() {
        // The bootstrapping fix, tested where it actually lives. If construction
        // ran first, a module whose constructor crashes the daemon could never be
        // switched off — the tool for switching it off needs the daemon.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let built = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = built.clone();
        let cat = vec![Installed {
            name: "crashy".to_owned(),
            version: "0.1.0".to_owned(),
            build: Build::InProcess(Box::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err("would have taken the daemon down".to_owned())
            })),
        }];
        let cfg = config_from(r#"{"domainOs": {"crashy": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &cat,
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        assert_eq!(
            built.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a switched-off module must not be constructed at all"
        );
        assert_eq!(
            body_json(get(&app, "/api/v1/crashy/ping").await).await["error"]["code"],
            "module_disabled"
        );
    }

    #[tokio::test]
    async fn an_unreadable_registry_constructs_nothing() {
        // We do not know what the user wanted, so we build nothing — same reason.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let built = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = built.clone();
        let cat = vec![Installed {
            name: "any".to_owned(),
            version: "0.1.0".to_owned(),
            build: Build::InProcess(Box::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err("never reached".to_owned())
            })),
        }];
        let (app, reports, _) = mount_all(
            &cat,
            tmp.path(),
            &hub,
            Err("os.json is not valid"),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert!(matches!(reports[0].outcome, MountOutcome::Degraded(_)));
        assert_eq!(built.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(
            body_json(get(&app, "/api/v1/any/ping").await).await["error"]["code"],
            "registry_invalid"
        );
    }

    #[tokio::test]
    async fn a_module_that_fails_to_construct_still_has_a_name_and_a_namespace() {
        // It used to vanish from the reports entirely, so `agent24 os disable` was
        // refused for a name that "did not exist" — in exactly the situation where
        // a user most needs to switch it off.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let (app, reports) = mount(
            &[broken_entry("brokenbuild", "manifest invalid")],
            tmp.path(),
            &hub,
        )
        .await;

        assert_eq!(reports[0].name, "brokenbuild");
        assert_eq!(reports[0].namespace, "/api/v1/brokenbuild");
        match &reports[0].outcome {
            MountOutcome::Degraded(why) => {
                assert!(why.contains("could not be constructed"), "{why}");
                assert!(why.contains("manifest invalid"), "{why}");
            }
            other => panic!("expected Degraded, got {other:?}"),
        }
        assert_eq!(
            get(&app, "/api/v1/brokenbuild/ping").await.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "and its namespace answers 503, not 404"
        );
    }

    #[tokio::test]
    async fn two_disabled_twins_still_collide_on_their_name() {
        // Skipped entries used to be appended AFTER `mount_all`, so they never
        // claimed a name: two disabled twins both "succeeded" and their namespaces
        // could register overlapping routes.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(r#"{"domainOs": {"twin": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &[
                entry(FakeModule::new("twin")),
                entry(FakeModule::new("twin")),
            ],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        assert!(
            matches!(reports[1].outcome, MountOutcome::Refused(_)),
            "the second twin must lose on NAME, not be reported Disabled too: {:?}",
            reports[1].outcome
        );
        // And exactly one namespace was registered — a second would have panicked
        // on an overlapping route, which is why this test builds the router at all.
        assert_eq!(
            get(&app, "/api/v1/twin/ping").await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn disabling_one_module_does_not_make_its_own_entry_look_like_a_typo() {
        // `provided` used to be the CONSTRUCTED subset, so switching Sin90 off
        // removed it from that set and its own `sin90: false` entry was then read
        // as a typo for a module the build does not have — degrading every OTHER
        // module. With one module the damage was invisible; with two it is not.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let cfg = config_from(r#"{"domainOs": {"alpha": {"enabled": false}}}"#);
        let (app, reports, _) = mount_all(
            &[
                entry(FakeModule::new("alpha")),
                entry(FakeModule::new("beta")),
            ],
            tmp.path(),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Disabled);
        assert_eq!(
            reports[1].outcome,
            MountOutcome::Mounted,
            "the OTHER module must be unaffected: {:?}",
            reports[1].outcome
        );
        assert_eq!(
            get(&app, "/api/v1/beta/ping").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn an_invalid_catalogue_name_is_refused_without_construction() {
        // The catalogue names a module before any manifest exists, so nothing else
        // would have checked it — and the name becomes a URL segment and a
        // directory either way. An entry called `bad/name` would otherwise reach
        // `disabled_namespace` and try to mount a route no manifest could claim.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        for bad in ["bad/name", "", "Health", "../escape"] {
            let cat = vec![Installed {
                name: bad.to_owned(),
                version: "0.1.0".to_owned(),
                build: Build::InProcess(Box::new(|| panic!("must never be constructed"))),
            }];
            let (_, reports) = mount(&cat, tmp.path(), &hub).await;
            match &reports[0].outcome {
                MountOutcome::Refused(why) => {
                    assert!(why.contains("not a usable module name"), "{bad:?}: {why}")
                }
                other => panic!("{bad:?} must be refused, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_manifest_that_disagrees_with_its_catalogue_entry_is_refused() {
        // The catalogue and the manifest are two sources for one identity, so they
        // can diverge. A name mismatch would route the module under one identity
        // while it emitted events under another; a version mismatch would have
        // `agent24 os` state one version while another was running.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();

        let m = FakeModule::new("truthful");
        let wrong_name = Installed {
            name: "claimed".to_owned(),
            version: m.manifest().version().to_owned(),
            build: Build::InProcess(Box::new(move || Ok(m.clone() as Arc<dyn DomainModule>))),
        };
        let (_, reports) = mount(&[wrong_name], tmp.path(), &hub).await;
        match &reports[0].outcome {
            MountOutcome::Refused(why) => assert!(why.contains("manifest says"), "{why}"),
            other => panic!("expected Refused, got {other:?}"),
        }

        let m = FakeModule::new("truthful");
        let wrong_version = Installed {
            name: "truthful".to_owned(),
            version: "9.9.9".to_owned(),
            build: Build::InProcess(Box::new(move || Ok(m.clone() as Arc<dyn DomainModule>))),
        };
        let (_, reports) = mount(&[wrong_version], tmp.path(), &hub).await;
        match &reports[0].outcome {
            MountOutcome::Refused(why) => assert!(why.contains("version"), "{why}"),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_module_that_failed_to_open_its_store_holds_no_grants() {
        // `granted` means what a LIVE module holds. This one got as far as having
        // its grants computed and then never received a KernelCtx, so reporting
        // them would say it holds capabilities it does not.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let bad = FakeModule::with("brokenstore", "in_process_crate", true);
        let (_, reports) = mount(&[entry(bad)], tmp.path(), &hub).await;
        assert!(matches!(reports[0].outcome, MountOutcome::Degraded(_)));
        assert!(reports[0].granted.is_empty());
    }

    // ---------- ME-2: declared resources ----------

    #[tokio::test]
    async fn a_missing_declared_model_is_reported_but_still_mounts() {
        // Reporting, not refusing. Most of a module's surface does not touch the
        // model; refusing to mount would turn a partial limitation into a total
        // outage, and the user would lose the working parts too.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        // APPENDED, not substituted: the base manifest has no `requires_models`
        // line at all, so a `.replace` is a silent no-op — which is exactly what
        // the first run of this test caught, by reporting Satisfied.
        let yaml = format!(
            "{}requires_models: [ornith-9b, absent-model]\n",
            manifest_yaml("hungry", "in_process_crate")
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let inv = TestModels(Ok(vec!["ornith-9b".to_owned()]));
        let (app, reports, _) = mount_all(
            &[entry(m)],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &inv,
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert_eq!(
            reports[0].resources,
            ResourceStatus::MissingModels(vec!["absent-model".to_owned()]),
            "only the ACTUALLY missing one is named"
        );
        assert_eq!(
            get(&app, "/api/v1/hungry/ping").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn an_unreachable_provider_is_not_reported_as_a_missing_model() {
        // "Install this model" and "start your provider" are different
        // instructions. Collapsing them sends the user hunting for a model they
        // already have.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = format!(
            "{}requires_models: [ornith-9b]\n",
            manifest_yaml("hungry", "in_process_crate")
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let inv = TestModels(Err("provider timed out".to_owned()));
        let (_, reports, _) = mount_all(
            &[entry(m)],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &inv,
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        match &reports[0].resources {
            ResourceStatus::Unknown(why) => assert!(why.contains("timed out"), "{why}"),
            other => panic!("an unreachable provider must be Unknown, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_module_declaring_no_models_is_satisfied_even_with_no_providers() {
        // The common case must not be noisy: a module that needs nothing is fine
        // on a daemon with no providers at all.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("frugal");
        let (_, reports, _) = mount_all(
            &[entry(m)],
            tmp.path(),
            &hub,
            Ok(&all_enabled()),
            &TestModels(Err("nothing configured".to_owned())),
            None,
            Err("no process host in this test"),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].resources, ResourceStatus::Satisfied);
    }

    #[tokio::test]
    async fn a_capability_the_kernel_cannot_serve_is_not_granted() {
        // The manifest asks for `scheduler`, which KERNEL_GRANTS does not include
        // because there is no handle to hand out yet. Granting it would be a lie.
        //
        // This used to use `memory` — until F1 gave memory a real handle, at which
        // point the kernel COULD serve it and the test was asserting the opposite
        // of the truth. The example has to be a capability that is still
        // unimplemented, or the test stops meaning anything.
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let yaml = manifest_yaml("greedy", "in_process_crate").replace(
            "kernel_capabilities: [events]",
            "kernel_capabilities: [events, scheduler]",
        );
        let m = FakeModule::from_yaml(&yaml, false);
        let (_, reports) = mount(&[entry(m)], tmp.path(), &hub).await;
        assert_eq!(reports[0].granted, vec!["events".to_owned()]);
    }

    /// Judgement 21 (T7b/ME-3e): `RESERVED_KERNEL_SEGMENTS` really does
    /// block a module literally named `module-approvals` — the REST
    /// endpoints this design added — the same way it already blocks
    /// `health`/`approvals`/etc. Without this entry, such a module would
    /// panic the daemon at startup on the overlapping route rather than
    /// being refused.
    #[tokio::test]
    async fn module_approvals_is_a_reserved_kernel_segment() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = crate::events::EventsHub::default();
        let m = FakeModule::new("module-approvals");
        let (_, reports) = mount(&[entry(m)], tmp.path(), &hub).await;
        assert!(
            matches!(reports[0].outcome, MountOutcome::Refused(_)),
            "{:?}",
            reports[0]
        );
    }

    // ── ME4-1.4.1 (design §6, §11 C5.1) ─────────────────────────────────────
    //
    // Named with a `scheduler_callback` substring so `cargo test -p agent24d
    // scheduler_callback` selects it alongside `crate::scheduler_callback`'s
    // own unit tests, even though a real handshake needs this module's own
    // out-of-process test rig (`write_package_with`/`discovered`/`test_host`),
    // which `scheduler_callback.rs` itself has no access to.

    const SCHEDULER_PROBE_MODULE: &str = r#"import hashlib, json, os, socket, threading
name = os.environ["A24_MODULE_NAME"]
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
init_resp = json.loads(f.readline())
provides = init_resp.get("result", {}).get("offer", {}).get("provides", [])
offers_scheduler = any("_a24/scheduler/upsert".startswith(p) for p in provides)
upsert_req = {"jsonrpc": "2.0", "id": "2", "method": "_a24/scheduler/upsert",
              "params": {"key": "probe.key", "spec": {"type": "every", "secs": 3600}}}
cb.sendall((json.dumps(upsert_req) + "\n").encode())
upsert_resp = json.loads(f.readline())
# FU-83: write-then-rename, same as the `probe.json.tmp`/`os.replace` pattern
# above (see its own comment, FU-78) — a plain `open(..., "w")` here let a
# concurrent reader observe a half-written `probe.json`.
with open("probe.json.tmp", "w") as out:
    json.dump({"offers_scheduler": offers_scheduler, "upsert_response": upsert_resp}, out)
os.replace("probe.json.tmp", "probe.json")
while f.readline():
    pass
"#;

    /// C5.1, over a REAL package process and a REAL `initialize` handshake:
    /// a module granted `scheduler` gets `MountReport.granted == ["scheduler"]`,
    /// its handshake's `offer.provides` includes `_a24/scheduler/upsert`, and a
    /// real `_a24/scheduler/upsert` call over its callback socket succeeds. A
    /// module granted SOME OTHER capability — `events`, not `scheduler`
    /// (review round 2, M3: not "granted nothing at all", which a bug like
    /// `if !granted.is_empty() { push(...) }` would still pass) — gets the
    /// negative of all three: `granted == ["events"]`, no scheduler offer,
    /// and the scheduler call comes back `forbidden` (proving the method
    /// exists — it is NOT `-32601` — but this module cannot use it).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scheduler_callback_forbidden_without_grant_and_offered_and_working_with_it() {
        for (name, capabilities, expect_granted) in [
            ("granted", "[scheduler]", true),
            ("ungranted", "[events]", false),
        ] {
            let tmp = tempfile::Builder::new()
                .prefix("a24")
                .tempdir_in("/tmp")
                .unwrap();
            let packages = tmp.path().join("packages");
            write_package_with(&packages, name, capabilities, SCHEDULER_PROBE_MODULE);
            let host = test_host(tmp.path());
            let hub = crate::events::EventsHub::default();
            // Review round 2, M2: kept independently of `CallbackDeps` (which
            // is deliberately not `Clone`, L3) so the test can inspect the
            // SAME `Scheduler`/store `mount_all` was actually given, after
            // the real subprocess call below.
            let deps = test_callback_deps().await;
            let scheduler_handle = deps.scheduler.clone();
            let (_, reports, _) = mount_all(
                &discovered(&packages),
                &tmp.path().join("os"),
                &hub,
                Ok(&all_enabled()),
                &no_models(),
                None,
                Ok(&host),
                &test_approval_broker(&hub).await,
                deps,
            )
            .await;
            assert_eq!(
                reports[0].outcome,
                MountOutcome::Mounted,
                "{:?}",
                reports[0]
            );
            assert_eq!(
                reports[0].granted,
                if expect_granted {
                    vec!["scheduler".to_owned()]
                } else {
                    vec!["events".to_owned()]
                },
                "MountReport.granted for {name:?}"
            );

            let probe_path = packages.join(name).join("probe.json");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let probe: serde_json::Value = loop {
                if let Ok(bytes) = std::fs::read(&probe_path) {
                    break serde_json::from_slice(&bytes).unwrap();
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the module never wrote its probe"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            };

            assert_eq!(
                probe["offers_scheduler"].as_bool(),
                Some(expect_granted),
                "the real handshake's offer for {name:?} must include \
                 `_a24/scheduler/` exactly when granted"
            );
            let upsert_response = &probe["upsert_response"];
            if expect_granted {
                assert!(
                    upsert_response.get("error").is_none(),
                    "a granted module's real upsert call must succeed: {upsert_response}"
                );
                assert_eq!(
                    upsert_response["result"]["outcome"].as_str(),
                    Some("created"),
                    "{upsert_response}"
                );
                // Review round 2, M2: the row really landed in the STORE
                // `mount_all` was given, under the MOUNT's own name as owner
                // (never anything the module could claim in `params`) — the
                // callback handler's `owner` field pinned to the mount
                // identity, proven from outside the callback entirely.
                let rows = scheduler_handle.list_module(name).await.unwrap();
                assert!(
                    rows.iter().any(|r| r.key == "probe.key"),
                    "the real upsert must have landed under owner {name:?}: {rows:?}"
                );
            } else {
                assert_eq!(
                    upsert_response["error"]["data"]["kind"].as_str(),
                    Some("forbidden"),
                    "an ungranted module's real call: {upsert_response}"
                );
            }

            for s in host.supervisors.close().running {
                s.handle.stop().await.expect("a clean stop");
            }
        }
    }

    // ── ME4-4.2.2b2 (design §2.4, §8 J2) ────────────────────────────────────

    const MODEL_PROBE_MODULE: &str = r#"import hashlib, json, os, socket, threading
name = os.environ["A24_MODULE_NAME"]
with open("domain-os.yml", "rb") as f:
    digest = "sha256:" + hashlib.sha256(f.read()).hexdigest()
listener = socket.socket(fileno=int(os.environ["A24_LISTEN_FD"]))
def serve():
    while True:
        conn, _ = listener.accept()
        conn.close()
threading.Thread(target=serve, daemon=True).start()
cb = socket.socket(socket.AF_UNIX)
cb.connect(os.environ["A24_CALLBACK_SOCK"])
req = {"jsonrpc": "2.0", "id": "1", "method": "initialize", "params": {
    "protocol_versions": {"min": 1, "max": 1000}, "module": name,
    "manifest_digest": digest, "auth_token": os.environ["A24_HANDSHAKE_TOKEN"],
    "capabilities": []}}
cb.sendall((json.dumps(req) + "\n").encode())
f = cb.makefile("rb")
init_resp = json.loads(f.readline())
provides = init_resp.get("result", {}).get("offer", {}).get("provides", [])
offers_model = any("_a24/model/complete".startswith(p) for p in provides)
complete_req = {"jsonrpc": "2.0", "id": "2", "method": "_a24/model/complete",
                "params": {"messages": [{"role": "user", "content": "hi"}]}}
cb.sendall((json.dumps(complete_req) + "\n").encode())
complete_resp = json.loads(f.readline())
# FU-83: write-then-rename, same as the `probe.json.tmp`/`os.replace` pattern
# elsewhere in this module (see the scheduler probe's own comment, FU-78) —
# a plain `open(..., "w")` here let a concurrent reader observe a
# half-written `probe.json`.
with open("probe.json.tmp", "w") as out:
    json.dump({"offers_model": offers_model, "complete_response": complete_resp}, out)
os.replace("probe.json.tmp", "probe.json")
while f.readline():
    pass
"#;

    /// J2, over a REAL package process and a REAL `initialize` handshake —
    /// same shape as `scheduler_callback_forbidden_without_grant_and_offered_and_working_with_it`
    /// above: a module granted `models` gets `MountReport.granted ==
    /// ["models"]`, its handshake's `offer.provides` includes
    /// `_a24/model/complete`, and a real call over its callback socket is
    /// NOT `forbidden` (the router has no providers in this test, so it
    /// comes back `unavailable` — proving the method is reachable and
    /// routes, not that it succeeds). A module granted some OTHER
    /// capability gets the negative of all three: `granted == ["events"]`,
    /// no model offer, and the call comes back `forbidden` (proving the
    /// method exists — it is NOT `-32601` — but this module cannot use it).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn model_grant_forbidden_without_it_offered_and_working_with_it() {
        for (name, capabilities, expect_granted) in [
            ("modelgranted", "[models]", true),
            ("modelungranted", "[events]", false),
        ] {
            let tmp = tempfile::Builder::new()
                .prefix("a24")
                .tempdir_in("/tmp")
                .unwrap();
            let packages = tmp.path().join("packages");
            write_package_with(&packages, name, capabilities, MODEL_PROBE_MODULE);
            let host = test_host(tmp.path());
            let hub = crate::events::EventsHub::default();
            let deps = test_callback_deps_with_models().await;
            let (_, reports, _) = mount_all(
                &discovered(&packages),
                &tmp.path().join("os"),
                &hub,
                Ok(&all_enabled()),
                &no_models(),
                None,
                Ok(&host),
                &test_approval_broker(&hub).await,
                deps,
            )
            .await;
            assert_eq!(
                reports[0].outcome,
                MountOutcome::Mounted,
                "{:?}",
                reports[0]
            );
            assert_eq!(
                reports[0].granted,
                if expect_granted {
                    vec!["models".to_owned()]
                } else {
                    vec!["events".to_owned()]
                },
                "MountReport.granted for {name:?}"
            );

            let probe_path = packages.join(name).join("probe.json");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let probe: serde_json::Value = loop {
                if let Ok(bytes) = std::fs::read(&probe_path) {
                    break serde_json::from_slice(&bytes).unwrap();
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the module never wrote its probe"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            };

            assert_eq!(
                probe["offers_model"].as_bool(),
                Some(expect_granted),
                "the real handshake's offer for {name:?} must include \
                 `_a24/model/` exactly when granted"
            );
            let complete_response = &probe["complete_response"];
            if expect_granted {
                assert_ne!(
                    complete_response["error"]["data"]["kind"].as_str(),
                    Some("forbidden"),
                    "a granted module's real call must reach the router, not be refused: \
                     {complete_response}"
                );
                assert_eq!(
                    complete_response["error"]["data"]["kind"].as_str(),
                    Some("unavailable"),
                    "no provider is configured in this test, so the router itself must \
                     refuse it: {complete_response}"
                );
            } else {
                assert_eq!(
                    complete_response["error"]["data"]["kind"].as_str(),
                    Some("forbidden"),
                    "an ungranted module's real call: {complete_response}"
                );
            }

            for s in host.supervisors.close().running {
                s.handle.stop().await.expect("a clean stop");
            }
        }
    }

    /// M1 (Opus review round on top of `bb6fb0e`): J2's missing negative —
    /// a module that DOES request `models` and IS granted the capability
    /// (`granted.has(Capability::Models)` is true) must still get NOTHING if
    /// the daemon itself has no model deps configured (`CallbackDeps.models:
    /// None` — `test_callback_deps()`, not `_with_models()`). `model_grant`
    /// is the AND of both halves (design §2.4): `MountReport.granted` must
    /// not list `models`, `provides` must not include `_a24/model/`, and a
    /// real call must come back `forbidden` — the exact same observable
    /// shape as a module that never asked for `models` at all (invariant
    /// #134, same rule `memory_grant.is_some()` already follows for memory).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn model_grant_is_none_when_the_daemon_has_no_model_deps_even_if_granted() {
        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package_with(&packages, "modelnodeps", "[models]", MODEL_PROBE_MODULE);
        let host = test_host(tmp.path());
        let hub = crate::events::EventsHub::default();
        // `models: None` — the daemon built no router at all, unlike
        // `test_callback_deps_with_models()`.
        let deps = test_callback_deps().await;
        let (_, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            deps,
        )
        .await;
        assert_eq!(
            reports[0].outcome,
            MountOutcome::Mounted,
            "{:?}",
            reports[0]
        );
        assert_eq!(
            reports[0].granted,
            Vec::<String>::new(),
            "requesting models when the daemon has no model deps must not be granted: {:?}",
            reports[0]
        );

        let probe_path = packages.join("modelnodeps").join("probe.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let probe: serde_json::Value = loop {
            if let Ok(bytes) = std::fs::read(&probe_path) {
                break serde_json::from_slice(&bytes).unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the module never wrote its probe"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(
            probe["offers_model"].as_bool(),
            Some(false),
            "no `_a24/model/` offer when the daemon has no model deps, even \
             though the module was granted the capability: {probe}"
        );
        assert_eq!(
            probe["complete_response"]["error"]["data"]["kind"].as_str(),
            Some("forbidden"),
            "{}",
            probe["complete_response"]
        );

        for s in host.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// Review round 2, M2 (second half): the ONLY way to actually exercise
    /// (and mutation-test) "the scheduler token bucket is built OUTSIDE
    /// `build_methods_for`'s per-generation closure, so a restart reuses it"
    /// is to call the REAL `build_methods_for` and invoke its returned
    /// closure TWICE — a real subprocess crash-restart would prove the same
    /// thing, but far more slowly and with no more coverage of the actual
    /// bug surface (which is purely: where, textually, does
    /// `RateLimiter::new` sit?). Real `dispatch()` + real `Handler::call()`
    /// against BOTH `Methods` values, no mocks.
    #[tokio::test]
    async fn scheduler_token_bucket_survives_a_restart_through_the_real_build_methods_for() {
        let hub = crate::events::EventsHub::default();
        let broker = test_approval_broker(&hub).await;
        let deps = test_callback_deps().await;
        let granted = Grants::granting(&[Capability::Scheduler], KERNEL_OOP_GRANTS);
        let methods_for = build_methods_for(
            "probe".to_owned(),
            granted,
            None,
            broker,
            crate::os_memory::MemoryEntitlement::NONE,
            deps.scheduler.clone(),
            None,
            None,
            None,
            None,
        );

        async fn call_list(
            methods: &agent24_os_proto::rpc::Methods,
            id: usize,
        ) -> Result<serde_json::Value, agent24_os_proto::rpc::RpcError> {
            let frame = serde_json::to_vec(&serde_json::json!({
                "jsonrpc": "2.0", "id": id.to_string(), "method": "_a24/scheduler/list", "params": {},
            }))
            .unwrap();
            match agent24_os_proto::rpc::dispatch(&frame, methods, &|_| false) {
                agent24_os_proto::rpc::Dispatch::Call {
                    handler, params, ..
                } => handler.call(params).await,
                agent24_os_proto::rpc::Dispatch::Respond(r) => r.outcome,
                _ => panic!("unexpected dispatch outcome (Cancel/Ignore) for a plain call"),
            }
        }

        // Generation 1 (the module's first start).
        let gen1 =
            agent24_os_proto::drain::Generation::serving_at("/tmp/does-not-need-to-exist".into());
        assert!(gen1.ready());
        let methods1 = methods_for(&gen1);
        for i in 0..300 {
            call_list(&methods1, i)
                .await
                .unwrap_or_else(|e| panic!("call {i} must succeed: {e:?}"));
        }
        // Drain until the bucket actually refuses a call. The bucket refills one
        // token per *real* second (it has no injected clock), so a loaded runner
        // can hand back a token or two while these 300 awaits are in flight; the
        // old "call 301 must fail" assertion was really asserting wall-clock luck.
        // The bound stays far below the 300-token capacity, so a bucket that had
        // reset would still be caught.
        let mut err = call_list(&methods1, 300).await;
        let mut next_id = 301;
        while err.is_ok() && next_id < 350 {
            err = call_list(&methods1, next_id).await;
            next_id += 1;
        }
        let err = err.unwrap_err();
        assert_eq!(
            err.kind,
            Some(agent24_os_proto::rpc::ErrorKind::RateLimited)
        );

        // "Restart": the supervisor calls `methods_for` again with a NEW
        // `Generation` after a crash — same closure, same captured
        // `Arc<RateLimiter>`. Still exhausted.
        let gen2 =
            agent24_os_proto::drain::Generation::serving_at("/tmp/does-not-need-to-exist".into());
        assert!(gen2.ready());
        let methods2 = methods_for(&gen2);
        // Still exhausted after the "restart" — bounded the same way, and far
        // below the capacity, so a bucket that reset inside the closure fails here.
        let mut err2 = call_list(&methods2, 0).await;
        let mut id2 = 1;
        while err2.is_ok() && id2 < 10 {
            err2 = call_list(&methods2, id2).await;
            id2 += 1;
        }
        let err2 = err2.unwrap_err();
        assert_eq!(
            err2.kind,
            Some(agent24_os_proto::rpc::ErrorKind::RateLimited),
            "the bucket must not reset across a restart — if this went green after \
             moving `RateLimiter::new` for the scheduler bucket INSIDE the \
             `move |generation| {{…}}` closure, that mutation was not caught"
        );
    }

    /// J10 (跨代, design §8): same shape as
    /// `scheduler_token_bucket_survives_a_restart_through_the_real_build_methods_for`
    /// above, for `model_grant` — built ONCE by `mount_package` (here: the
    /// test itself, standing in for it) and merely `.clone()`d inside
    /// `build_methods_for`'s per-generation closure. A restarted generation
    /// must see the SAME `Arc<RateLimiter>`, not a fresh one. Positive
    /// control: a DIFFERENT module's first call is unaffected — proving the
    /// exhaustion is per-module, not a global fluke.
    #[tokio::test]
    async fn model_callback_rate_survives_a_restart_through_the_real_build_methods_for() {
        let hub = crate::events::EventsHub::default();
        let broker = test_approval_broker(&hub).await;
        let deps = test_callback_deps_with_models().await;

        async fn call_complete(
            methods: &agent24_os_proto::rpc::Methods,
            id: usize,
        ) -> Result<serde_json::Value, agent24_os_proto::rpc::RpcError> {
            let frame = serde_json::to_vec(&serde_json::json!({
                "jsonrpc": "2.0", "id": id.to_string(), "method": "_a24/model/complete",
                "params": {"messages": [{"role": "user", "content": "hi"}]},
            }))
            .unwrap();
            match agent24_os_proto::rpc::dispatch(&frame, methods, &|_| false) {
                agent24_os_proto::rpc::Dispatch::Call {
                    handler, params, ..
                } => handler.call(params).await,
                agent24_os_proto::rpc::Dispatch::Respond(r) => r.outcome,
                _ => panic!("unexpected dispatch outcome (Cancel/Ignore) for a plain call"),
            }
        }

        // L2 (Opus review round on top of `bb6fb0e`): a frozen, ADVANCEABLE
        // clock (same shape as model_callback.rs's own
        // `the_31st_call_is_rate_limited_and_refill_lets_the_32nd_through`)
        // — no dependency on the wall clock actually taking 0.5 tokens/sec
        // to refill during the loop below, and it lets a positive control
        // advance time by exactly 2s to prove the SAME bucket refills rather
        // than merely staying exhausted forever. Built directly via
        // `ModelGrant::with_clock`, bypassing `crate::model_callback::model_grant`
        // (whose granted/deps gating is already J2/M1's job, not J10's).
        struct Movable(std::sync::Mutex<std::time::Instant>);
        impl crate::events_emit::Clock for Movable {
            fn now(&self) -> std::time::Instant {
                *self.0.lock().unwrap()
            }
        }
        let clock = Arc::new(Movable(std::sync::Mutex::new(std::time::Instant::now())));

        let granted = Grants::granting(&[Capability::Models], KERNEL_OOP_GRANTS);
        let model_grant = crate::model_callback::ModelGrant::with_clock(
            "probe".to_owned(),
            ModelAccess::LocalOnly,
            deps.models
                .clone()
                .expect("test_callback_deps_with_models sets this"),
            clock.clone(),
        );
        let methods_for = build_methods_for(
            "probe".to_owned(),
            granted,
            None,
            broker.clone(),
            crate::os_memory::MemoryEntitlement::NONE,
            deps.scheduler.clone(),
            Some(model_grant),
            None,
            None,
            None,
        );

        // Generation 1: exhaust the 30-call burst. No provider is configured
        // (`test_callback_deps_with_models`'s router is empty), so every call
        // reaches the router and fails `unavailable` — admission and the
        // token bucket are both spent BEFORE routing (§5, "busy 不花令牌" is
        // the ONE exception), so this still exhausts the bucket.
        let gen1 = agent24_os_proto::drain::Generation::serving_at(
            "/tmp/me4s2b2-does-not-need-to-exist".into(),
        );
        assert!(gen1.ready());
        let methods1 = methods_for(&gen1);
        for i in 0..30 {
            let err = call_complete(&methods1, i).await.unwrap_err();
            assert_eq!(
                err.kind,
                Some(agent24_os_proto::rpc::ErrorKind::Unavailable),
                "call {i}: {err:?}"
            );
        }
        let err30 = call_complete(&methods1, 30).await.unwrap_err();
        assert_eq!(
            err30.kind,
            Some(agent24_os_proto::rpc::ErrorKind::RateLimited)
        );

        // "Restart": the supervisor calls `methods_for` again with a NEW
        // `Generation` after a crash — same closure, same captured
        // `ModelGrant` (same `Arc<RateLimiter>`). Still exhausted.
        let gen2 = agent24_os_proto::drain::Generation::serving_at(
            "/tmp/me4s2b2-does-not-need-to-exist".into(),
        );
        assert!(gen2.ready());
        let methods2 = methods_for(&gen2);
        let err2 = call_complete(&methods2, 0).await.unwrap_err();
        assert_eq!(
            err2.kind,
            Some(agent24_os_proto::rpc::ErrorKind::RateLimited),
            "the bucket must not reset across a restart — if this went green after \
             moving `model_grant` construction INSIDE the `move |generation| {{…}}` \
             closure, that mutation was not caught"
        );

        // L2 positive control: MODEL_RATE_REFILL_PER_SEC = 0.5, so +2s on the
        // SAME clock (still the same `Arc<RateLimiter>`, second generation)
        // refills exactly one token — proving the bucket is a real,
        // refilling rate limiter and not merely "always empty after any use".
        *clock.0.lock().unwrap() += std::time::Duration::from_secs(2);
        let err_after_refill = call_complete(&methods2, 1).await.unwrap_err();
        assert_eq!(
            err_after_refill.kind,
            Some(agent24_os_proto::rpc::ErrorKind::Unavailable),
            "one token refilled after 2s must let the call reach the (empty) \
             router, not stay rate-limited: {err_after_refill:?}"
        );

        // Positive control: a DIFFERENT module's `ModelGrant` is a fresh
        // bucket — proving the exhaustion above is per-module, not global
        // (the two share the SAME `ModelAdmission`, from the same `deps`).
        let granted_other = Grants::granting(&[Capability::Models], KERNEL_OOP_GRANTS);
        let model_grant_other = crate::model_callback::model_grant(
            "other",
            ModelAccess::LocalOnly,
            &granted_other,
            deps.models.as_ref(),
        );
        let methods_for_other = build_methods_for(
            "other".to_owned(),
            granted_other,
            None,
            broker,
            crate::os_memory::MemoryEntitlement::NONE,
            deps.scheduler.clone(),
            model_grant_other,
            None,
            None,
            None,
        );
        let gen_other = agent24_os_proto::drain::Generation::serving_at(
            "/tmp/me4s2b2-does-not-need-to-exist".into(),
        );
        assert!(gen_other.ready());
        let methods_other = methods_for_other(&gen_other);
        let err_other = call_complete(&methods_other, 0).await.unwrap_err();
        assert_eq!(
            err_other.kind,
            Some(agent24_os_proto::rpc::ErrorKind::Unavailable),
            "a fresh module's first call must not be rate-limited: {err_other:?}"
        );
    }

    fn logged_script(log: &std::path::Path, name: &str, crash: bool) -> String {
        let mark = format!(
            "import os\n_fd = os.open({log:?}, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)\n\
             os.write(_fd, ({name:?} + \"\\n\").encode())\nos.close(_fd)\n"
        );
        if crash {
            format!("{mark}raise SystemExit(1)\n")
        } else {
            let body =
                PACKAGE_MODULE.replace("os.environ[\"A24_MODULE_NAME\"]", &format!("{name:?}"));
            format!("{mark}{body}")
        }
    }

    fn write_logged(packages: &Path, name: &str, log: &std::path::Path, crash: bool) {
        write_package_with(packages, name, "[]", &logged_script(log, name, crash));
    }

    async fn ready_body(app: &Router, uri: &str) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let res = get(app, uri).await;
            if res.status() == StatusCode::OK {
                let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{uri} never became ready ({})",
                res.status()
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Cold packages stay down until warmup, an admitted call, an authorized
    /// tool check, or a due delivery. Disabled and missing names are not started.
    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn warmup_and_first_use_share_one_start_and_skip_disabled() {
        use crate::component_activation::{ActivateError, ActivationPhase};
        use agent24_tools::ModuleToolRuntime;

        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let log = tmp.path().join("launch.log");
        for name in ["sin90", "documents", "forms"] {
            write_logged(&packages, name, &log, false);
        }
        write_logged(&packages, "email", &log, true);
        amend_manifest(
            &packages,
            "sin90",
            "warmup_priority: -1\nrequires_models:\n  - missing-model\n",
        );
        let bundled = crate::late_adopt::BundledCatalog::scan(
            &packages,
            &agent24_os_packages::test_support::signature_policy(),
        );
        for name in ["other", "listener", "pager", "duebox", "tooled"] {
            write_logged(&packages, name, &log, false);
        }
        let sin90_yaml =
            std::fs::read_to_string(packages.join("sin90").join("domain-os.yml")).unwrap();
        assert!(DomainOsManifest::from_yaml(&sin90_yaml).is_ok());

        let cfg = config_from(r#"{"domainOs":{"forms":{"enabled":false}}}"#);
        let mut host = test_host(tmp.path());
        let activation =
            crate::component_activation::ComponentActivation::new(host.shutdown.clone());
        activation.set_warmup(bundled.warmup_order());
        host.activation = Some(std::sync::Arc::clone(&activation));
        let hub = crate::events::EventsHub::default();
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&cfg),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;

        for name in [
            "sin90",
            "documents",
            "other",
            "listener",
            "pager",
            "duebox",
            "tooled",
            "email",
        ] {
            assert_eq!(activation.phase(name), ActivationPhase::Cold, "{name}");
        }
        assert_eq!(activation.phase("forms"), ActivationPhase::Absent);
        assert!(!activation.knows("forms"));
        assert!(activation.launch_order().is_empty());
        let sin90 = reports.iter().find(|r| r.name == "sin90").unwrap();
        assert_eq!(sin90.outcome, MountOutcome::Mounted);
        assert_eq!(
            sin90.resources,
            ResourceStatus::MissingModels(vec!["missing-model".to_owned()])
        );
        assert_eq!(
            reports.iter().find(|r| r.name == "forms").unwrap().outcome,
            MountOutcome::Disabled
        );

        let forms = get(&app, "/api/v1/forms/hi").await;
        assert_eq!(forms.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_json(forms).await["error"]["code"], "module_disabled");
        let missing = get(&app, "/api/v1/not-installed/hi").await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            activation.ensure("not-installed").await,
            Err(ActivateError::NotInstalled)
        );
        assert_eq!(
            activation.ensure("forms").await,
            Err(ActivateError::NotInstalled)
        );
        assert!(activation.launch_order().is_empty());
        assert!(!cfg.is_enabled("forms"));

        let runtime = crate::module_tool_runtime::AgentModuleToolRuntime::new(
            std::collections::HashSet::from([("tooled".to_owned(), "ping".to_owned())]),
        );
        runtime
            .supervisors_slot()
            .set(std::sync::Arc::clone(&host.supervisors))
            .unwrap_or_else(|_| panic!("slot must be empty"));
        runtime
            .activation_slot()
            .set(std::sync::Arc::clone(&activation))
            .unwrap_or_else(|_| panic!("slot must be empty"));
        assert!(runtime.current_run("tooled").is_none());
        assert!(runtime.check_available("tooled", "nope").await.is_err());
        assert!(!activation.launch_order().iter().any(|n| n == "tooled"));
        runtime.check_available("tooled", "ping").await.unwrap();
        assert_eq!(activation.phase("tooled"), ActivationPhase::Up);

        assert_eq!(
            ready_body(&app, "/api/v1/other/hi").await,
            "hello from other"
        );

        let (first, second) = tokio::join!(activation.ensure("pager"), activation.ensure("pager"));
        first.unwrap();
        second.unwrap();
        assert_eq!(
            activation
                .launch_order()
                .iter()
                .filter(|n| n.as_str() == "pager")
                .count(),
            1
        );
        let written = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(written.lines().filter(|line| *line == "pager").count(), 1);

        let deliverer = crate::scheduler_deliver::ModuleDeliverer::new(
            crate::scheduler_deliver::PRODUCTION_LIMITS,
        );
        deliverer.set_supervisors(std::sync::Arc::clone(&host.supervisors));
        deliverer.set_activation(std::sync::Arc::clone(&activation));
        let forms_fire = deliverer
            .deliver(
                &agent24_scheduler::ModuleScheduleKey {
                    owner_module: "forms".to_owned(),
                    module_key: "k".to_owned(),
                },
                &agent24_scheduler::FireId::from_stored("fire_forms".to_owned()),
                "tick",
                "2026-09-23T09:00:00Z",
                "2026-09-23T09:00:00Z",
            )
            .await;
        assert_eq!(
            forms_fire,
            agent24_scheduler::FireOutcome::Deferred {
                reason: agent24_scheduler::DeferReason::NotRunning,
            }
        );
        assert!(!activation.launch_order().iter().any(|n| n == "forms"));
        let due = deliverer
            .deliver(
                &agent24_scheduler::ModuleScheduleKey {
                    owner_module: "duebox".to_owned(),
                    module_key: "k".to_owned(),
                },
                &agent24_scheduler::FireId::from_stored("fire_due".to_owned()),
                "tick",
                "2026-09-23T09:00:00Z",
                "2026-09-23T09:00:00Z",
            )
            .await;
        assert!(
            matches!(due, agent24_scheduler::FireOutcome::ModuleDelivered { .. }),
            "{due:?}"
        );
        assert!(activation.launch_order().iter().any(|n| n == "duebox"));

        let mut resident = std::collections::HashSet::new();
        resident.insert("listener".to_owned());
        resident.insert("forms".to_owned());
        resident.insert("duebox".to_owned());
        activation.run_boot(resident).await;
        assert_eq!(
            activation.launch_order(),
            [
                "tooled",
                "other",
                "pager",
                "duebox",
                "sin90",
                "documents",
                "email",
                "listener",
            ]
        );
        assert!(matches!(
            activation.phase("email"),
            ActivationPhase::Failed | ActivationPhase::Starting
        ));
        assert_eq!(activation.phase("listener"), ActivationPhase::Up);
        assert_eq!(activation.phase("sin90"), ActivationPhase::Up);
        assert_eq!(activation.phase("documents"), ActivationPhase::Up);
        assert!(!activation.launch_order().iter().any(|n| n == "forms"));
        assert!(!cfg.is_enabled("forms"));
        assert_eq!(
            activation
                .launch_order()
                .iter()
                .filter(|n| n.as_str() == "duebox")
                .count(),
            1
        );
        assert_eq!(
            ready_body(&app, "/api/v1/sin90/hi").await,
            "hello from sin90"
        );

        for s in host.supervisors.close().running {
            let _ = s.handle.stop().await;
        }
    }

    /// A cancelled token does not replace a cold registration, and a module
    /// that did start stops through the supervisor list.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_cancels_a_cold_start_and_stops_a_live_module() {
        use crate::component_activation::{ActivateError, ActivationPhase};

        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        write_package(&packages, "solo");
        let mut host = test_host(tmp.path());
        let activation =
            crate::component_activation::ComponentActivation::new(host.shutdown.clone());
        host.activation = Some(std::sync::Arc::clone(&activation));
        let hub = crate::events::EventsHub::default();
        let _ = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        host.shutdown.cancel();
        assert_eq!(
            activation.ensure("solo").await,
            Err(ActivateError::ShuttingDown)
        );
        assert!(activation.launch_order().is_empty());
        assert_eq!(activation.phase("solo"), ActivationPhase::Cold);

        let tmp2 = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages2 = tmp2.path().join("packages");
        write_package(&packages2, "solo2");
        let mut host2 = test_host(tmp2.path());
        let activation2 =
            crate::component_activation::ComponentActivation::new(host2.shutdown.clone());
        host2.activation = Some(std::sync::Arc::clone(&activation2));
        let hub2 = crate::events::EventsHub::default();
        let _ = mount_all(
            &discovered(&packages2),
            &tmp2.path().join("os"),
            &hub2,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host2),
            &test_approval_broker(&hub2).await,
            test_callback_deps().await,
        )
        .await;
        activation2.ensure("solo2").await.unwrap();
        assert_eq!(activation2.phase("solo2"), ActivationPhase::Up);
        for s in host2.supervisors.close().running {
            s.handle.stop().await.expect("a clean stop");
        }
    }

    /// A cold package that is stopped or disabled after mount does not start
    /// on first use, warmup, an admitted call, an authorized tool check, or a
    /// due delivery. An enable of a sibling still starts that sibling.
    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cold_stop_or_disable_does_not_start_and_an_enable_still_does() {
        use crate::component_activation::{ActivateError, ActivationPhase};
        use agent24_tools::ModuleToolRuntime;

        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let log = tmp.path().join("launch.log");
        for name in ["coldbox", "offbox", "staybox"] {
            write_logged(&packages, name, &log, false);
        }
        let mut host = test_host(tmp.path());
        let activation =
            crate::component_activation::ComponentActivation::new(host.shutdown.clone());
        host.activation = Some(std::sync::Arc::clone(&activation));
        let hub = crate::events::EventsHub::default();
        let (app, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        for name in ["coldbox", "offbox", "staybox"] {
            assert_eq!(activation.phase(name), ActivationPhase::Cold, "{name}");
        }
        assert!(std::fs::read_to_string(&log).unwrap_or_default().is_empty());

        let mut state = crate::server::tests::state().await;
        state.activation = Some(std::sync::Arc::clone(&activation));
        state.supervisors = Some(std::sync::Arc::clone(&host.supervisors));
        state.os_reports = std::sync::Arc::new(reports);
        let cfg_path = tmp.path().join("os.json");
        let stopped = crate::os_routes::stop_now_os(
            axum::extract::State(state.clone()),
            axum::extract::Path("coldbox".to_owned()),
        )
        .await;
        assert!(stopped.status().is_success(), "{}", stopped.status());
        assert!(!cfg_path.exists(), "uninstall stop must not write os.json");
        let disable = crate::os_routes::patch_os_at(
            axum::extract::State(state.clone()),
            axum::extract::Path("offbox".to_owned()),
            axum::http::Request::builder()
                .method("PATCH")
                .uri("/api/v1/os/offbox")
                .body(axum::body::Body::from(r#"{"enabled":false}"#))
                .unwrap(),
            Some(cfg_path.clone()),
        )
        .await;
        assert!(disable.status().is_success(), "{}", disable.status());
        let enable = crate::os_routes::patch_os_at(
            axum::extract::State(state.clone()),
            axum::extract::Path("staybox".to_owned()),
            axum::http::Request::builder()
                .method("PATCH")
                .uri("/api/v1/os/staybox")
                .body(axum::body::Body::from(r#"{"enabled":true}"#))
                .unwrap(),
            Some(cfg_path.clone()),
        )
        .await;
        assert!(enable.status().is_success(), "{}", enable.status());

        let cfg = crate::os_config::OsConfig::load(&cfg_path).unwrap();
        assert!(cfg.is_enabled("coldbox"));
        assert!(!cfg.is_enabled("offbox"));
        assert!(cfg.is_enabled("staybox"));
        assert_eq!(activation.phase("coldbox"), ActivationPhase::Failed);
        assert_eq!(activation.phase("offbox"), ActivationPhase::Failed);
        assert_eq!(activation.phase("staybox"), ActivationPhase::Cold);

        for name in ["coldbox", "offbox"] {
            assert_eq!(
                activation.ensure(name).await,
                Err(ActivateError::Failed("disabled".to_owned())),
                "{name}"
            );
        }
        let cold_http = get(&app, "/api/v1/coldbox/hi").await;
        assert_eq!(cold_http.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body_json(cold_http).await["error"]["code"],
            "module_not_ready"
        );
        let runtime = crate::module_tool_runtime::AgentModuleToolRuntime::new(
            std::collections::HashSet::from([("coldbox".to_owned(), "ping".to_owned())]),
        );
        runtime
            .supervisors_slot()
            .set(std::sync::Arc::clone(&host.supervisors))
            .unwrap_or_else(|_| panic!("slot must be empty"));
        runtime
            .activation_slot()
            .set(std::sync::Arc::clone(&activation))
            .unwrap_or_else(|_| panic!("slot must be empty"));
        assert!(runtime.check_available("coldbox", "ping").await.is_err());
        let deliverer = crate::scheduler_deliver::ModuleDeliverer::new(
            crate::scheduler_deliver::PRODUCTION_LIMITS,
        );
        deliverer.set_supervisors(std::sync::Arc::clone(&host.supervisors));
        deliverer.set_activation(std::sync::Arc::clone(&activation));
        let due = deliverer
            .deliver(
                &agent24_scheduler::ModuleScheduleKey {
                    owner_module: "offbox".to_owned(),
                    module_key: "k".to_owned(),
                },
                &agent24_scheduler::FireId::from_stored("fire_off".to_owned()),
                "tick",
                "2026-09-23T09:00:00Z",
                "2026-09-23T09:00:00Z",
            )
            .await;
        assert_eq!(
            due,
            agent24_scheduler::FireOutcome::Deferred {
                reason: agent24_scheduler::DeferReason::NotReady,
            }
        );
        assert!(std::fs::read_to_string(&log).unwrap_or_default().is_empty());

        activation.ensure("staybox").await.unwrap();
        assert_eq!(activation.phase("staybox"), ActivationPhase::Up);
        let mut resident = std::collections::HashSet::new();
        resident.insert("coldbox".to_owned());
        resident.insert("offbox".to_owned());
        resident.insert("staybox".to_owned());
        activation.run_boot(resident).await;
        assert_eq!(activation.launch_order(), ["staybox"]);
        let written = std::fs::read_to_string(&log).unwrap();
        assert_eq!(written.lines().filter(|line| *line == "staybox").count(), 1);
        assert!(
            !written
                .lines()
                .any(|line| line == "coldbox" || line == "offbox")
        );
        let cfg = crate::os_config::OsConfig::load(&cfg_path).unwrap();
        assert!(cfg.is_enabled("coldbox"));
        assert!(!cfg.is_enabled("offbox"));
        assert!(cfg.is_enabled("staybox"));

        for s in host.supervisors.close().running {
            let _ = s.handle.stop().await;
        }
    }

    /// Deferred mount publishes the route without hashing again. A byte that
    /// changed after the tool-registration check still does not run: the
    /// supervisor hashes immediately before spawn.
    #[tokio::test]
    async fn deferred_mount_skips_the_pre_route_recheck_and_still_checks_before_spawn() {
        use crate::component_activation::ActivationPhase;

        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let dir = write_integrity_marker(&packages, "remote");
        let shutdown = tokio_util::sync::CancellationToken::new();
        let policy = agent24_os_packages::test_support::signature_policy();
        let scan = agent24_os_packages::test_support::scan(&packages, &shutdown);
        let mut catalogue = catalogue_from_found(scan.found);
        assert!(retain_rechecked(&mut catalogue, &shutdown, &policy).is_empty());
        let bin = dir.join("bin/mod");
        agent24_os_packages::test_support::make_writable(&bin).unwrap();
        let mut bytes = std::fs::read(&bin).unwrap();
        bytes.push(1);
        std::fs::write(&bin, bytes).unwrap();

        let mut host = test_host(tmp.path());
        let activation =
            crate::component_activation::ComponentActivation::new(host.shutdown.clone());
        host.activation = Some(std::sync::Arc::clone(&activation));
        let hub = crate::events::EventsHub::default();
        let root = tmp.path().join("os");
        let (_app, reports, _) = mount_all(
            &catalogue,
            &root,
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(reports[0].outcome, MountOutcome::Mounted);
        assert_eq!(reports[0].resources, ResourceStatus::Satisfied);
        assert!(root.join("remote").is_dir());
        assert_eq!(activation.phase("remote"), ActivationPhase::Cold);
        assert!(host.supervisors.statuses().is_empty());

        let started = activation.ensure("remote").await;
        assert!(started.is_err(), "{started:?}");
        assert!(!root.join("remote").join("executed").exists());
        for s in host.supervisors.close().running {
            let _ = s.handle.stop().await;
        }
    }

    async fn os_row(
        state: &crate::server::AppState,
        path: &std::path::Path,
        name: &str,
    ) -> serde_json::Value {
        let response = crate::os_routes::render_at(state, Some(path.to_path_buf()));
        assert!(response.status().is_success(), "{}", response.status());
        let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        body["modules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|module| module["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing from {body}"))
    }

    async fn component_row(state: &crate::server::AppState, name: &str) -> serde_json::Value {
        let body = crate::component_routes::host_components_json(state).await;
        body["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|component| component["id"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing from {body}"))
    }

    /// A stop that passes the pre-check and runs `retire` before `start_with`
    /// answers with no supervisor registered. The re-check under that lock
    /// must not spawn: the launch log stays empty.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retire_in_the_start_window_does_not_spawn() {
        use crate::component_activation::{ActivateError, ActivationPhase, StartWindow};

        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let log = tmp.path().join("launch.log");
        write_logged(&packages, "racebox", &log, false);
        let mut host = test_host(tmp.path());
        let activation =
            crate::component_activation::ComponentActivation::new(host.shutdown.clone());
        host.activation = Some(std::sync::Arc::clone(&activation));
        let hub = crate::events::EventsHub::default();
        let (_app, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        assert_eq!(activation.phase("racebox"), ActivationPhase::Cold);

        let window = StartWindow::new();
        activation.arm_start_window(std::sync::Arc::clone(&window));
        let mut state = crate::server::tests::state().await;
        state.activation = Some(std::sync::Arc::clone(&activation));
        state.supervisors = Some(std::sync::Arc::clone(&host.supervisors));
        state.os_reports = std::sync::Arc::new(reports);

        let starter = {
            let activation = std::sync::Arc::clone(&activation);
            tokio::spawn(async move { activation.ensure("racebox").await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), window.entered())
            .await
            .expect("launch never reached the gap before start_with");
        let stopped = crate::os_routes::stop_now_os(
            axum::extract::State(state),
            axum::extract::Path("racebox".to_owned()),
        )
        .await;
        assert!(stopped.status().is_success(), "{}", stopped.status());
        let bytes = axum::body::to_bytes(stopped.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["stopped"], true, "{body}");
        assert!(
            host.supervisors.statuses().is_empty(),
            "the stop answered before any supervisor was registered"
        );
        window.release();

        assert_eq!(
            starter.await.unwrap(),
            Err(ActivateError::Failed("disabled".to_owned()))
        );
        assert_eq!(activation.phase("racebox"), ActivationPhase::Failed);
        assert!(
            host.supervisors.statuses().is_empty(),
            "the re-check must not register a supervisor after the stop"
        );
        assert!(
            !host.supervisors.is_disabled("racebox"),
            "a supervisor was started and then disabled after the stop had answered"
        );
        assert!(!activation.launch_order().iter().any(|n| n == "racebox"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let written = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(
                !written.lines().any(|line| line == "racebox"),
                "the module started after the stop answered:\n{written}"
            );
            if std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        for supervised in host.supervisors.close().running {
            let _ = supervised.handle.stop().await;
        }
    }

    /// A cold module is mounted and waiting, on `os list` and `/components`.
    /// `stop_now` and a disable followed by enable both retire it for this
    /// process, so the list asks for a restart while a module that was never
    /// retired stays on standby.
    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cold_module_is_standby_and_reenable_after_retire_needs_a_restart() {
        use crate::component_activation::ActivateError;

        let tmp = tempfile::Builder::new()
            .prefix("a24")
            .tempdir_in("/tmp")
            .unwrap();
        let packages = tmp.path().join("packages");
        let log = tmp.path().join("launch.log");
        for name in ["showbox", "stopbox", "backbox"] {
            write_logged(&packages, name, &log, false);
        }
        let mut host = test_host(tmp.path());
        let activation =
            crate::component_activation::ComponentActivation::new(host.shutdown.clone());
        host.activation = Some(std::sync::Arc::clone(&activation));
        let hub = crate::events::EventsHub::default();
        let (_app, reports, _) = mount_all(
            &discovered(&packages),
            &tmp.path().join("os"),
            &hub,
            Ok(&all_enabled()),
            &no_models(),
            None,
            Ok(&host),
            &test_approval_broker(&hub).await,
            test_callback_deps().await,
        )
        .await;
        let mut state = crate::server::tests::state().await;
        state.activation = Some(std::sync::Arc::clone(&activation));
        state.supervisors = Some(std::sync::Arc::clone(&host.supervisors));
        state.os_reports = std::sync::Arc::new(reports);
        let cfg_path = tmp.path().join("os.json");

        for name in ["showbox", "stopbox", "backbox"] {
            let row = os_row(&state, &cfg_path, name).await;
            assert_eq!(row["enabled"], true, "{name} {row}");
            assert_eq!(row["state"], "mounted", "{name} {row}");
            assert_eq!(row["detail"], "standby", "{name} {row}");
            assert_eq!(row["restart_required"], false, "{name} {row}");
            let component = component_row(&state, name).await;
            assert_eq!(component["state"], "installed", "{name} {component}");
            assert_eq!(component["reason"], "standby", "{name} {component}");
        }

        let stopped = crate::os_routes::stop_now_os(
            axum::extract::State(state.clone()),
            axum::extract::Path("stopbox".to_owned()),
        )
        .await;
        assert!(stopped.status().is_success(), "{}", stopped.status());
        let stopped_row = os_row(&state, &cfg_path, "stopbox").await;
        assert_eq!(stopped_row["enabled"], true, "{stopped_row}");
        assert_eq!(stopped_row["state"], "degraded", "{stopped_row}");
        assert_eq!(stopped_row["detail"], "stopped", "{stopped_row}");
        assert_eq!(stopped_row["restart_required"], true, "{stopped_row}");
        let stopped_component = component_row(&state, "stopbox").await;
        assert_eq!(stopped_component["state"], "stopped", "{stopped_component}");
        assert!(
            stopped_component.get("reason").is_none(),
            "{stopped_component}"
        );
        assert_eq!(
            activation.ensure("stopbox").await,
            Err(ActivateError::Failed("disabled".to_owned()))
        );

        let disable = crate::os_routes::patch_os_at(
            axum::extract::State(state.clone()),
            axum::extract::Path("backbox".to_owned()),
            axum::http::Request::builder()
                .method("PATCH")
                .uri("/api/v1/os/backbox")
                .body(axum::body::Body::from(r#"{"enabled":false}"#))
                .unwrap(),
            Some(cfg_path.clone()),
        )
        .await;
        assert!(disable.status().is_success(), "{}", disable.status());
        let enable = crate::os_routes::patch_os_at(
            axum::extract::State(state.clone()),
            axum::extract::Path("backbox".to_owned()),
            axum::http::Request::builder()
                .method("PATCH")
                .uri("/api/v1/os/backbox")
                .body(axum::body::Body::from(r#"{"enabled":true}"#))
                .unwrap(),
            Some(cfg_path.clone()),
        )
        .await;
        assert!(enable.status().is_success(), "{}", enable.status());
        let enabled_row = os_row(&state, &cfg_path, "backbox").await;
        assert_eq!(enabled_row["enabled"], true, "{enabled_row}");
        assert_eq!(enabled_row["state"], "degraded", "{enabled_row}");
        assert_eq!(enabled_row["detail"], "stopped", "{enabled_row}");
        assert_eq!(enabled_row["restart_required"], true, "{enabled_row}");
        let enabled_component = component_row(&state, "backbox").await;
        assert_eq!(enabled_component["state"], "stopped", "{enabled_component}");
        assert_eq!(
            activation.ensure("backbox").await,
            Err(ActivateError::Failed("disabled".to_owned()))
        );

        let waiting = os_row(&state, &cfg_path, "showbox").await;
        assert_eq!(waiting["state"], "mounted", "{waiting}");
        assert_eq!(waiting["detail"], "standby", "{waiting}");
        assert_eq!(waiting["restart_required"], false, "{waiting}");
        let waiting_component = component_row(&state, "showbox").await;
        assert_eq!(
            waiting_component["state"], "installed",
            "{waiting_component}"
        );
        assert_eq!(
            waiting_component["reason"], "standby",
            "{waiting_component}"
        );

        activation.ensure("showbox").await.unwrap();
        let written = std::fs::read_to_string(&log).unwrap();
        assert_eq!(written.lines().filter(|line| *line == "showbox").count(), 1);
        assert!(
            !written
                .lines()
                .any(|line| line == "stopbox" || line == "backbox"),
            "{written}"
        );
        for supervised in host.supervisors.close().running {
            let _ = supervised.handle.stop().await;
        }
    }
}
