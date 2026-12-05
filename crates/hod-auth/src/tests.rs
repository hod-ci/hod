use proptest::prelude::*;
use uuid::Uuid;

use super::*;

const USER: Principal = Principal::User(UserId(Uuid::nil()));

const fn token(cap: TokenRole) -> Principal {
    Principal::Token {
        user: UserId(Uuid::nil()),
        cap,
    }
}

/// The callers in the table, with what they were granted on a private
/// project in an org whose default project role is `run`.
fn callers(public: bool) -> Vec<(&'static str, Principal, Grants)> {
    let g = Grants {
        public,
        ..Grants::NONE
    };
    let member = |role| Grants {
        org_role: Some(role),
        ..g
    };
    vec![
        ("anonymous", Principal::Anonymous, g),
        ("non-member", USER, g),
        ("viewer", USER, member(Role::Viewer)),
        (
            "viewer + manage",
            USER,
            Grants {
                project_role: Some(ProjectRole::Manage),
                ..member(Role::Viewer)
            },
        ),
        ("member", USER, member(Role::Member)),
        (
            "member (default read)",
            USER,
            Grants {
                org_default: ProjectRole::Read,
                ..member(Role::Member)
            },
        ),
        ("owner", USER, member(Role::Owner)),
        (
            "server admin user",
            USER,
            Grants {
                server_admin: true,
                ..g
            },
        ),
        ("admin token", Principal::ServerAdmin, g),
        (
            "owner's read token",
            token(TokenRole::Read),
            member(Role::Owner),
        ),
        (
            "owner's run token",
            token(TokenRole::Run),
            member(Role::Owner),
        ),
        (
            "owner's manage token",
            token(TokenRole::Manage),
            member(Role::Owner),
        ),
        (
            "owner's owner token",
            token(TokenRole::Owner),
            member(Role::Owner),
        ),
        (
            "viewer's owner token",
            token(TokenRole::Owner),
            member(Role::Viewer),
        ),
        ("non-member's token", token(TokenRole::Owner), g),
    ]
}

fn cell(r: Result<(), Denied>) -> &'static str {
    match r {
        Ok(()) => "yes",
        Err(Denied::SignIn) => "401",
        Err(Denied::NotVisible) => "404",
        Err(Denied::Needs(_)) => "403",
        Err(Denied::NeedsBrowser) => "403 browser",
    }
}

/// The table in design/auth.md, section 3, as the code has it: what
/// each caller gets for each action, on a private and on a public project.
fn table(public: bool) -> String {
    let callers = callers(public);
    let mut out = String::from("| action | needs | fresh |");
    for (name, ..) in &callers {
        out.push_str(&format!(" {name} |"));
    }
    out.push_str("\n|---|---|");
    out.push_str(&"---|".repeat(callers.len() + 1));
    for &action in Action::ALL {
        let fresh = match freshness(action) {
            Freshness::Any => "",
            Freshness::Recent => "step-up",
            Freshness::RecentBrowser => "browser step-up",
            Freshness::Browser => "browser",
        };
        out.push_str(&format!(
            "\n| {} | {} | {fresh} |",
            action.as_str(),
            required(action)
        ));
        for (_, p, g) in &callers {
            out.push_str(&format!(" {} |", cell(authorize(*p, g, action))));
        }
    }
    out.push('\n');
    out
}

#[test]
fn the_permission_table_on_a_private_project() {
    insta::assert_snapshot!(table(false));
}

#[test]
fn the_permission_table_on_a_public_project() {
    insta::assert_snapshot!(table(true));
}

/// Each `ALL` holds every variant, lowest first: `FromStr` finds names
/// through it, so a role it missed couldn't be parsed.
#[test]
fn every_role_is_in_all_in_order() {
    use strum::VariantArray as _;
    fn check<T: Copy + Ord + std::fmt::Debug>(all: &[T], variants: &[T]) {
        assert!(all.is_sorted(), "{all:?} isn't lowest first");
        let mut sorted = variants.to_vec();
        sorted.sort();
        assert_eq!(all, sorted, "ALL doesn't list every variant once");
    }
    check(&Role::ALL, Role::VARIANTS);
    check(&ProjectRole::ALL, ProjectRole::VARIANTS);
    check(&TokenRole::ALL, TokenRole::VARIANTS);
}

#[test]
fn roles_parse_from_their_names() {
    for r in Role::ALL {
        assert_eq!(r.as_str().parse::<Role>(), Ok(r));
    }
    for r in ProjectRole::ALL {
        assert_eq!(r.as_str().parse::<ProjectRole>(), Ok(r));
    }
    for r in TokenRole::ALL {
        assert_eq!(r.as_str().parse::<TokenRole>(), Ok(r));
    }
    assert!("admin".parse::<TokenRole>().is_err());
    assert!("admin".parse::<Role>().is_err());
    assert!("Owner".parse::<Role>().is_err());
    assert!("write".parse::<ProjectRole>().is_err());
}

fn any_role() -> impl Strategy<Value = Option<Role>> {
    prop::option::of(prop::sample::select(Role::ALL.to_vec()))
}

fn any_project_role() -> impl Strategy<Value = ProjectRole> {
    prop::sample::select(ProjectRole::ALL.to_vec())
}

fn any_grants() -> impl Strategy<Value = Grants> {
    (
        any::<bool>(),
        any_role(),
        any_project_role(),
        prop::option::of(any_project_role()),
        any::<bool>(),
    )
        .prop_map(
            |(server_admin, org_role, org_default, project_role, public)| Grants {
                server_admin,
                org_role,
                org_default,
                project_role,
                public,
            },
        )
}

fn any_cap() -> impl Strategy<Value = TokenRole> {
    prop::sample::select(TokenRole::ALL.to_vec())
}

fn any_action() -> impl Strategy<Value = Action> {
    prop::sample::select(Action::ALL.to_vec())
}

proptest! {
    /// Raising any grant never takes an action away.
    #[test]
    fn more_grants_never_lose_an_action(g in any_grants(), action in any_action()) {
        if authorize(USER, &g, action).is_err() {
            return Ok(());
        }
        let higher_org = g.org_role.map(|r| Role::ALL.into_iter().filter(|&h| h >= r).collect())
            .unwrap_or_else(|| Role::ALL.to_vec());
        for org_role in higher_org {
            let h = Grants { org_role: Some(org_role), ..g };
            prop_assert!(authorize(USER, &h, action).is_ok(), "{h:?} {action:?}");
        }
        for project_role in ProjectRole::ALL.into_iter().filter(|&p| g.project_role.is_none_or(|r| p >= r)) {
            let h = Grants { project_role: Some(project_role), ..g };
            prop_assert!(authorize(USER, &h, action).is_ok(), "{h:?} {action:?}");
        }
        let h = Grants { server_admin: true, public: true, ..g };
        prop_assert!(authorize(USER, &h, action).is_ok(), "{:?} {:?}", h, action);
    }

    /// Someone outside the org gets nothing from a private project, and
    /// only reads a public one.
    #[test]
    fn outsiders_read_public_projects_only(g in any_grants(), action in any_action()) {
        let g = Grants { server_admin: false, org_role: None, ..g };
        for p in [Principal::Anonymous, USER] {
            let role = project_role(p, &g);
            prop_assert_eq!(role, g.public.then_some(ProjectRole::Read));
            if authorize(p, &g, action).is_ok() {
                prop_assert!(
                    matches!(required(action), Need::Project(ProjectRole::Read) | Need::Browse | Need::Anyone)
                        || (p == USER && matches!(required(action), Need::SignedIn | Need::User)),
                    "{:?} may {:?}", p, action
                );
            }
        }
    }

    /// A token never does more than its user could, nor more than its cap
    /// allows a user who holds exactly that role.
    #[test]
    fn tokens_never_exceed_their_user_or_their_cap(
        g in any_grants(),
        cap in any_cap(),
        action in any_action(),
    ) {
        if authorize(token(cap), &g, action).is_ok() {
            prop_assert!(authorize(USER, &g, action).is_ok(), "{g:?} {cap:?} {action:?}");
            prop_assert!(required(action) != Need::ServerAdmin);
            let capped = Grants {
                server_admin: false,
                org_role: Some(cap.org_cap()),
                org_default: cap.project_cap(),
                project_role: Some(cap.project_cap()),
                ..g
            };
            prop_assert!(authorize(USER, &capped, action).is_ok(), "{capped:?} {action:?}");
        }
        prop_assert!(org_role(token(cap), &g) <= org_role(USER, &g));
        prop_assert!(project_role(token(cap), &g) <= project_role(USER, &g));
    }

    /// Raising a token's cap never takes an action away.
    #[test]
    fn a_higher_cap_never_loses_an_action(g in any_grants(), cap in any_cap(), action in any_action()) {
        if authorize(token(cap), &g, action).is_ok() {
            for higher in TokenRole::ALL.into_iter().filter(|&h| h >= cap) {
                prop_assert!(authorize(token(higher), &g, action).is_ok(), "{higher:?} {action:?}");
            }
        }
    }

    /// A token never mints a token, nor does anything a server admin
    /// alone may.
    #[test]
    fn tokens_never_mint_tokens(g in any_grants(), cap in any_cap()) {
        let r = authorize(token(cap), &g, Action::TokenCreate);
        prop_assert!(matches!(r, Err(Denied::NeedsBrowser | Denied::NotVisible | Denied::Needs(_))));
        prop_assert!(authorize(token(cap), &g, Action::Users).is_err());
    }

    /// Joining an org and reading your account across orgs take a user's
    /// browser session: never a token, nor the admin token, which is
    /// nobody's.
    #[test]
    fn only_a_users_session_joins_or_reads_the_account(g in any_grants(), cap in any_cap()) {
        for action in [Action::InviteAccept, Action::OwnAccount] {
            prop_assert_eq!(authorize(token(cap), &g, action), Err(Denied::NeedsBrowser));
            prop_assert_eq!(authorize(Principal::ServerAdmin, &g, action), Err(Denied::Needs(Need::User)));
            prop_assert_eq!(authorize(Principal::Anonymous, &g, action), Err(Denied::SignIn));
            prop_assert!(authorize(USER, &g, action).is_ok());
        }
    }

    /// Server-admin users may do everything, and so may the admin token,
    /// except what only a user can (it has no account to join or read).
    #[test]
    fn server_admins_may_do_everything(g in any_grants(), action in any_action()) {
        if required(action) != Need::User {
            prop_assert!(authorize(Principal::ServerAdmin, &g, action).is_ok());
        }
        let admin = Grants { server_admin: true, ..g };
        prop_assert!(authorize(USER, &admin, action).is_ok());
    }

    /// Anonymous callers are only ever told to sign in.
    #[test]
    fn anonymous_callers_are_told_to_sign_in(g in any_grants(), action in any_action()) {
        let r = authorize(Principal::Anonymous, &g, action);
        prop_assert!(r.is_ok() || r == Err(Denied::SignIn));
    }

    /// A signed-in caller who can see the project is told what it needs;
    /// one who can't is told it doesn't exist.
    #[test]
    fn signed_in_callers_learn_existence_only_when_they_can_see_it(
        g in any_grants(),
        action in any_action(),
    ) {
        if let Need::Project(_) = required(action) {
            match authorize(USER, &g, action) {
                Err(Denied::NotVisible) => prop_assert!(project_role(USER, &g).is_none()),
                Err(Denied::Needs(_)) => prop_assert!(project_role(USER, &g).is_some()),
                Err(Denied::SignIn | Denied::NeedsBrowser) => prop_assert!(false, "a user is never told to sign in or use a browser"),
                Ok(()) => {}
            }
        }
    }
}

#[test]
fn user_ids_round_trip() {
    let id = Uuid::now_v7();
    let user = UserId::from_uuid(id);
    assert_eq!(user.as_uuid(), id);
    assert_eq!(user.to_string(), id.to_string());
}
