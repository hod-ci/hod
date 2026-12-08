//! Who may do what (design/auth.md, ADR-0020): roles, the actions the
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
pub mod token;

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
    /// The admin token from the server's config (`HOD_ADMIN_TOKEN`), or a
    /// session it signed in: may do anything, in every org.
    ServerAdmin,
    /// A signed-in user. Whether they are a server admin is in [`Grants`].
    User(UserId),
    /// A user's personal token (`hod_pat_`): what the user may do, capped at
    /// `cap`, in the one org the token is for. The server checks the org;
    /// here a token is never a server admin, and never mints a token.
    Token {
        /// Whose token it is.
        user: UserId,
        /// The most it may do.
        cap: TokenRole,
    },
}

impl Principal {
    /// The user acting, through a session or a token.
    pub fn user(self) -> Option<UserId> {
        match self {
            Principal::User(u) | Principal::Token { user: u, .. } => Some(u),
            Principal::Anonymous | Principal::ServerAdmin => None,
        }
    }
}

/// A role in an org, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(test, derive(strum::VariantArray))]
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
#[cfg_attr(test, derive(strum::VariantArray))]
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
    /// Every org role, lowest first; tests.rs checks it holds every variant.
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
    /// Every project role, lowest first; tests.rs checks it holds every variant.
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

/// The most a personal token may do, lowest first. A token gets the
/// lower of its user's role and this cap (design/auth.md, section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(test, derive(strum::VariantArray))]
pub enum TokenRole {
    /// Reads, as a viewer.
    Read,
    /// Also triggers, cancels and reruns runs, and creates projects.
    Run,
    /// Also changes project settings, secrets and schedules.
    Manage,
    /// Also the org's secrets, runners, members and settings.
    Owner,
}

impl TokenRole {
    /// Every cap, lowest first; tests.rs checks it holds every variant.
    pub const ALL: [TokenRole; 4] = [
        TokenRole::Read,
        TokenRole::Run,
        TokenRole::Manage,
        TokenRole::Owner,
    ];

    /// The cap's name, as stored and in the API.
    pub fn as_str(self) -> &'static str {
        match self {
            TokenRole::Read => "read",
            TokenRole::Run => "run",
            TokenRole::Manage => "manage",
            TokenRole::Owner => "owner",
        }
    }

    /// The highest org role the cap allows.
    pub fn org_cap(self) -> Role {
        match self {
            TokenRole::Read => Role::Viewer,
            TokenRole::Run | TokenRole::Manage => Role::Member,
            TokenRole::Owner => Role::Owner,
        }
    }

    /// The highest project role the cap allows.
    pub fn project_cap(self) -> ProjectRole {
        match self {
            TokenRole::Read => ProjectRole::Read,
            TokenRole::Run => ProjectRole::Run,
            TokenRole::Manage | TokenRole::Owner => ProjectRole::Manage,
        }
    }

    /// The highest cap a user with org role `role` can give a token: a
    /// cap above it would only promise what the token can't do.
    pub fn highest_for(role: Role) -> TokenRole {
        match role {
            Role::Viewer => TokenRole::Read,
            Role::Member => TokenRole::Manage,
            Role::Owner => TokenRole::Owner,
        }
    }
}

impl FromStr for TokenRole {
    type Err = UnknownRole;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        TokenRole::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownRole(s.to_string()))
    }
}

impl fmt::Display for TokenRole {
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
    /// Add a repository as a project before its first run
    /// (`POST /orgs/{org}/projects`): its owner then stores its secrets.
    ProjectAdd,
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
    /// Make one-time sign-in codes for the browser (`hod ui`).
    LoginCodes,
    /// See the server's version and default org.
    ServerInfo,
    /// See who you are signed in as: your session or token.
    Whoami,
    /// Mint a personal token for yourself, in a browser session.
    TokenCreate,
    /// List and revoke your own personal tokens.
    OwnTokens,
    /// List and revoke anyone's personal tokens in the org.
    OrgTokens,
    /// Join an org through an invite link, in a browser session.
    InviteAccept,
    /// See your own account across orgs (your tokens), in a browser
    /// session.
    OwnAccount,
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
    /// Anyone, signed in or not.
    Anyone,
    /// Any signed-in caller.
    SignedIn,
    /// A signed-in user, through a session or a token: not the admin
    /// token, which is nobody in particular.
    User,
    /// A server admin.
    ServerAdmin,
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Need::Project(r) => write!(f, "the {r} role on the project"),
            Need::Org(r) => write!(f, "the {r} role in the org"),
            Need::Browse => f.write_str("read access to a project in the org"),
            Need::Anyone => f.write_str("nothing"),
            Need::SignedIn => f.write_str("signing in"),
            Need::User => f.write_str("signing in as a user"),
            Need::ServerAdmin => f.write_str("a server admin"),
        }
    }
}

/// What an action needs (design/auth.md, section 3).
pub fn required(action: Action) -> Need {
    use Action::*;
    match action {
        RunRead | ScheduleRead => Need::Project(ProjectRole::Read),
        RunTrigger | RunCancel | RunRerun => Need::Project(ProjectRole::Run),
        ScheduleWrite | ProjectSecretRead | ProjectSecretWrite | ProjectSettings
        | ProjectMembers => Need::Project(ProjectRole::Manage),
        OrgBrowse => Need::Browse,
        OrgRead | TokenCreate | OwnTokens => Need::Org(Role::Viewer),
        ProjectCreate => Need::Org(Role::Member),
        ProjectAdd | OrgSecrets | Runners | OrgMembers | OrgSettings | Deliveries | Audit
        | OrgTokens => Need::Org(Role::Owner),
        Users | LoginCodes => Need::ServerAdmin,
        ServerInfo => Need::Anyone,
        Whoami => Need::SignedIn,
        InviteAccept | OwnAccount => Need::User,
    }
}

/// How recent a browser sign-in an action's changes need (design/auth.md,
/// section 6: step-up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// Any credential will do.
    Any,
    /// A session's changes need a sign-in under 10 minutes old. Tokens and
    /// the admin token act without one.
    Recent,
    /// Only a browser session signed in under 10 minutes ago: never a
    /// token.
    RecentBrowser,
    /// Only a browser session, of any age: never a token.
    Browser,
}

impl Freshness {
    /// A session's changes need a recent sign-in.
    pub fn needs_recent(self) -> bool {
        matches!(self, Freshness::Recent | Freshness::RecentBrowser)
    }

    /// Tokens may not do it.
    pub fn browser_only(self) -> bool {
        matches!(self, Freshness::RecentBrowser | Freshness::Browser)
    }
}

/// How fresh a sign-in `action`'s changes need. Reads never need one.
pub fn freshness(action: Action) -> Freshness {
    use Action::*;
    match action {
        ProjectSecretWrite | OrgSecrets | Runners | OrgMembers | ProjectMembers | OrgSettings
        | Users | LoginCodes => Freshness::Recent,
        TokenCreate => Freshness::RecentBrowser,
        InviteAccept | OwnAccount => Freshness::Browser,
        RunRead | RunTrigger | RunCancel | RunRerun | ScheduleRead | ScheduleWrite
        | ProjectSecretRead | ProjectSettings | ProjectCreate | ProjectAdd | OrgBrowse
        | OrgRead | Deliveries | Audit | ServerInfo | Whoami | OwnTokens | OrgTokens => {
            Freshness::Any
        }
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
    /// A token may not do this: it needs a browser session (403).
    NeedsBrowser,
}

/// Whether the principal is a server admin.
fn server_admin(principal: Principal, grants: &Grants) -> bool {
    match principal {
        Principal::ServerAdmin => true,
        Principal::User(_) => grants.server_admin,
        Principal::Anonymous | Principal::Token { .. } => false,
    }
}

/// The user's own org role, before any token cap.
fn uncapped_org_role(principal: Principal, grants: &Grants) -> Option<Role> {
    match principal {
        Principal::ServerAdmin => Some(Role::Owner),
        Principal::User(_) | Principal::Token { .. } if grants.server_admin => Some(Role::Owner),
        Principal::User(_) | Principal::Token { .. } => grants.org_role,
        Principal::Anonymous => None,
    }
}

/// The principal's role in the org: owner for server admins, nothing for
/// anonymous callers.
pub fn org_role(principal: Principal, grants: &Grants) -> Option<Role> {
    let role = uncapped_org_role(principal, grants);
    match principal {
        Principal::Token { cap, .. } => role.map(|r| r.min(cap.org_cap())),
        Principal::Anonymous | Principal::ServerAdmin | Principal::User(_) => role,
    }
}

/// The principal's role on the project (design/auth.md, section 2):
/// owners manage, members get the higher of the org's default and their
/// own role, viewers read at least, and anyone reads a public project.
/// A token gets the lower of that and its cap.
pub fn project_role(principal: Principal, grants: &Grants) -> Option<ProjectRole> {
    let own = match uncapped_org_role(principal, grants) {
        Some(Role::Owner) => Some(ProjectRole::Manage),
        Some(Role::Member) => Some(grants.org_default.max_opt(grants.project_role)),
        Some(Role::Viewer) => Some(ProjectRole::Read.max_opt(grants.project_role)),
        None => None,
    };
    let own = match principal {
        Principal::Token { cap, .. } => own.map(|r| r.min(cap.project_cap())),
        Principal::Anonymous | Principal::ServerAdmin | Principal::User(_) => own,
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
/// those who can see it but need more get [`Denied::Needs`]. A token
/// that may otherwise do a browser-only action ([`Freshness::browser_only`]) gets
/// [`Denied::NeedsBrowser`]. How recent a session's sign-in is, the server
/// checks against [`freshness`].
pub fn authorize(principal: Principal, grants: &Grants, action: Action) -> Result<(), Denied> {
    let need = required(action);
    let allowed = match need {
        Need::Project(r) => project_role(principal, grants).is_some_and(|have| have >= r),
        Need::Org(r) => org_role(principal, grants).is_some_and(|have| have >= r),
        Need::Browse => org_role(principal, grants).is_some() || grants.public,
        Need::Anyone => true,
        Need::SignedIn => principal != Principal::Anonymous,
        Need::User => principal.user().is_some(),
        Need::ServerAdmin => server_admin(principal, grants),
    };
    if allowed {
        if matches!(principal, Principal::Token { .. }) && freshness(action).browser_only() {
            return Err(Denied::NeedsBrowser);
        }
        return Ok(());
    }
    if principal == Principal::Anonymous {
        return Err(Denied::SignIn);
    }
    let visible = match need {
        Need::Project(_) => project_role(principal, grants).is_some(),
        Need::Org(_) | Need::Browse => org_role(principal, grants).is_some() || grants.public,
        Need::Anyone | Need::SignedIn | Need::User | Need::ServerAdmin => true,
    };
    if visible {
        Err(Denied::Needs(need))
    } else {
        Err(Denied::NotVisible)
    }
}
