//! Who may do what (docs/design/auth.md, ADR-0020): roles, the actions the
//! API offers, and [`authorize`], the one check every request goes through.
//!
//! The crate is pure: the server works out who is calling (a
//! [`Principal`]), the store loads what that principal was granted
//! ([`Grants`]), and [`authorize`] decides. Nothing here touches a database
//! or a request, so the whole table can be tested on its own.
//!
//! Roles are ordered, and the highest grant wins:
//! - org roles: `viewer < member < owner`;
//! - project roles: `read < run < manage`.
//!
//! [`required`] lists what each [`Action`] needs. It has no catch-all arm:
//! an action added without a rule doesn't compile.

use std::fmt;
use std::str::FromStr;

use uuid::Uuid;

#[cfg(test)]
mod tests;

/// A user, server-wide (users belong to orgs through memberships).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserId(Uuid);

impl UserId {
    /// The user with this ID. The ID itself proves nothing: what a user
    /// may do comes from [`Grants`].
    pub fn from_uuid(id: Uuid) -> UserId {
        UserId(id)
    }

    /// The user's ID.
    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Who is calling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal {
    /// No credentials: may read public projects, nothing else.
    Anonymous,
    /// The admin token from the server's config (`KILN_ADMIN_TOKEN`), or a
    /// session it signed in: may do anything, in every org.
    ServerAdmin,
    /// A signed-in user. Whether they are a server admin is in [`Grants`].
    User(UserId),
}

/// A role in an org, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    /// Reads every project in the org.
    Viewer,
    /// Gets the org's default project role on every project.
    Member,
    /// Manages every project, the org's members, runners and secrets.
    Owner,
}

/// A role on a project, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProjectRole {
    /// Sees runs, jobs, logs and files.
    Read,
    /// Also triggers, cancels and reruns runs.
    Run,
    /// Also changes settings, secrets, schedules and members.
    Manage,
}

/// A role name that isn't one of the roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownRole(pub String);

impl fmt::Display for UnknownRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown role {:?}", self.0)
    }
}

impl std::error::Error for UnknownRole {}

impl Role {
    /// Every org role, lowest first.
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Member, Role::Owner];

    /// The role's name, as stored and in the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Member => "member",
            Role::Owner => "owner",
        }
    }
}

impl FromStr for Role {
    type Err = UnknownRole;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Role::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownRole(s.to_string()))
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ProjectRole {
    /// Every project role, lowest first.
    pub const ALL: [ProjectRole; 3] = [ProjectRole::Read, ProjectRole::Run, ProjectRole::Manage];

    /// The role's name, as stored and in the API.
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectRole::Read => "read",
            ProjectRole::Run => "run",
            ProjectRole::Manage => "manage",
        }
    }
}

impl FromStr for ProjectRole {
    type Err = UnknownRole;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ProjectRole::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownRole(s.to_string()))
    }
}

impl fmt::Display for ProjectRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Defines [`Action`] and [`Action::ALL`] together, so the list can't miss
/// a variant.
macro_rules! actions {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Something the API lets a caller do. Each handler names one.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Action {
            $($(#[$doc])* $name,)*
        }

        impl Action {
            /// Every action.
            pub const ALL: &'static [Action] = &[$(Action::$name,)*];

            /// The action's name, for audit rows and error messages.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Action::$name => stringify!($name),)*
                }
            }
        }
    };
}

actions! {
    /// See a project's runs, jobs, logs, rows, files and events.
    RunRead,
    /// Start a run.
    RunTrigger,
    /// Cancel a run.
    RunCancel,
    /// Run a run again.
    RunRerun,
    /// See a project's schedules.
    ScheduleRead,
    /// Create, change, delete or start a schedule.
    ScheduleWrite,
    /// List a project's secret names.
    ProjectSecretRead,
    /// Set or delete a project secret.
    ProjectSecretWrite,
    /// Change a project's settings, such as whether it is public.
    ProjectSettings,
    /// Grant and revoke roles on a project.
    ProjectMembers,
    /// Create a project, by triggering the first run of a repository.
    ProjectCreate,
    /// List an org's projects and runs, or follow its events: the
    /// results are filtered to the projects the caller can read.
    OrgBrowse,
    /// Read org-wide things members share: components, the runner list.
    OrgRead,
    /// See or change org secrets.
    OrgSecrets,
    /// Create registration tokens, remove runners.
    Runners,
    /// See or change an org's members.
    OrgMembers,
    /// Change an org's settings, such as its default project role.
    OrgSettings,
    /// See an org's webhook deliveries.
    Deliveries,
    /// Read an org's audit log.
    Audit,
    /// List and create users.
    Users,
    /// Make one-time sign-in codes for the browser (`kiln ui`).
    LoginCodes,
    /// See the server's version and default org.
    ServerInfo,
}

/// What an action needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// At least this role on the project.
    Project(ProjectRole),
    /// At least this role in the org.
    Org(Role),
    /// Read access to at least one project in the org; lists are filtered.
    Browse,
    /// Any signed-in caller.
    SignedIn,
    /// A server admin.
    ServerAdmin,
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Need::Project(r) => write!(f, "the {r} role on the project"),
            Need::Org(r) => write!(f, "the {r} role in the org"),
            Need::Browse => f.write_str("read access to a project in the org"),
            Need::SignedIn => f.write_str("signing in"),
            Need::ServerAdmin => f.write_str("a server admin"),
        }
    }
}

/// What an action needs (docs/design/auth.md, section 3).
pub fn required(action: Action) -> Need {
    use Action::*;
    match action {
        RunRead | ScheduleRead => Need::Project(ProjectRole::Read),
        RunTrigger | RunCancel | RunRerun => Need::Project(ProjectRole::Run),
        ScheduleWrite | ProjectSecretRead | ProjectSecretWrite | ProjectSettings
        | ProjectMembers => Need::Project(ProjectRole::Manage),
        OrgBrowse => Need::Browse,
        OrgRead => Need::Org(Role::Viewer),
        ProjectCreate => Need::Org(Role::Member),
        OrgSecrets | Runners | OrgMembers | OrgSettings | Deliveries | Audit => {
            Need::Org(Role::Owner)
        }
        Users | LoginCodes => Need::ServerAdmin,
        ServerInfo => Need::SignedIn,
    }
}

/// What a principal was granted where it is acting, as the store loads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grants {
    /// The user is a server admin.
    pub server_admin: bool,
    /// The user's role in the org, if a member.
    pub org_role: Option<Role>,
    /// The project role the org gives its members.
    pub org_default: ProjectRole,
    /// The user's own role on the project, if granted one.
    pub project_role: Option<ProjectRole>,
    /// For a project: it is public. For the org as a whole: at least one
    /// of its projects is public.
    pub public: bool,
}

impl Grants {
    /// No grants at all, in an org whose default project role is `run`.
    pub const NONE: Grants = Grants {
        server_admin: false,
        org_role: None,
        org_default: ProjectRole::Run,
        project_role: None,
        public: false,
    };
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// The caller isn't signed in, and the action needs it (401).
    SignIn,
    /// The caller can't see the project or org at all: answer as if it
    /// didn't exist (404).
    NotVisible,
    /// The caller can see it but needs more (403).
    Needs(Need),
}

/// Whether the principal is a server admin.
fn server_admin(principal: Principal, grants: &Grants) -> bool {
    match principal {
        Principal::ServerAdmin => true,
        Principal::User(_) => grants.server_admin,
        Principal::Anonymous => false,
    }
}

/// The principal's role in the org: owner for server admins, nothing for
/// anonymous callers.
pub fn org_role(principal: Principal, grants: &Grants) -> Option<Role> {
    if server_admin(principal, grants) {
        return Some(Role::Owner);
    }
    match principal {
        Principal::User(_) => grants.org_role,
        Principal::Anonymous | Principal::ServerAdmin => None,
    }
}

/// The principal's role on the project (docs/design/auth.md, section 2):
/// owners manage, members get the higher of the org's default and their
/// own role, viewers read at least, and anyone reads a public project.
pub fn project_role(principal: Principal, grants: &Grants) -> Option<ProjectRole> {
    let own = match org_role(principal, grants) {
        Some(Role::Owner) => Some(ProjectRole::Manage),
        Some(Role::Member) => Some(grants.org_default.max_opt(grants.project_role)),
        Some(Role::Viewer) => Some(ProjectRole::Read.max_opt(grants.project_role)),
        None => None,
    };
    let public = grants.public.then_some(ProjectRole::Read);
    own.max(public)
}

impl ProjectRole {
    fn max_opt(self, other: Option<ProjectRole>) -> ProjectRole {
        other.map_or(self, |o| self.max(o))
    }
}

/// Whether `principal` may do `action`, given what it was granted.
///
/// Anonymous callers who may not are told to sign in. Signed-in callers
/// who can't see the project (or, for org actions, aren't in the org) get
/// [`Denied::NotVisible`], so a private project's existence doesn't leak;
/// those who can see it but need more get [`Denied::Needs`].
pub fn authorize(principal: Principal, grants: &Grants, action: Action) -> Result<(), Denied> {
    let need = required(action);
    let allowed = match need {
        Need::Project(r) => project_role(principal, grants).is_some_and(|have| have >= r),
        Need::Org(r) => org_role(principal, grants).is_some_and(|have| have >= r),
        Need::Browse => org_role(principal, grants).is_some() || grants.public,
        Need::SignedIn => principal != Principal::Anonymous,
        Need::ServerAdmin => server_admin(principal, grants),
    };
    if allowed {
        return Ok(());
    }
    if principal == Principal::Anonymous {
        return Err(Denied::SignIn);
    }
    let visible = match need {
        Need::Project(_) => project_role(principal, grants).is_some(),
        Need::Org(_) | Need::Browse => org_role(principal, grants).is_some() || grants.public,
        Need::SignedIn | Need::ServerAdmin => true,
    };
    if visible {
        Err(Denied::Needs(need))
    } else {
        Err(Denied::NotVisible)
    }
}
