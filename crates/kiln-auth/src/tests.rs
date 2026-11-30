use proptest::prelude::*;
use uuid::Uuid;

use super::*;

const USER: Principal = Principal::User(UserId(Uuid::nil()));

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
    ]
}

fn cell(r: Result<(), Denied>) -> &'static str {
    match r {
        Ok(()) => "yes",
        Err(Denied::SignIn) => "401",
        Err(Denied::NotVisible) => "404",
        Err(Denied::Needs(_)) => "403",
    }
}

/// The table in docs/design/auth.md, section 3, as the code has it: what
/// each caller gets for each action, on a private and on a public project.
fn table(public: bool) -> String {
    let callers = callers(public);
    let mut out = String::from("| action | needs |");
    for (name, ..) in &callers {
        out.push_str(&format!(" {name} |"));
    }
    out.push_str("\n|---|---|");
    out.push_str(&"---|".repeat(callers.len()));
    for &action in Action::ALL {
        out.push_str(&format!("\n| {} | {} |", action.as_str(), required(action)));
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

#[test]
fn roles_parse_from_their_names() {
    for r in Role::ALL {
        assert_eq!(r.as_str().parse::<Role>(), Ok(r));
    }
    for r in ProjectRole::ALL {
        assert_eq!(r.as_str().parse::<ProjectRole>(), Ok(r));
    }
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
                    matches!(required(action), Need::Project(ProjectRole::Read) | Need::Browse)
                        || (p == USER && required(action) == Need::SignedIn),
                    "{:?} may {:?}", p, action
                );
            }
        }
    }

    /// The admin token and server-admin users may do everything.
    #[test]
    fn server_admins_may_do_everything(g in any_grants(), action in any_action()) {
        prop_assert!(authorize(Principal::ServerAdmin, &g, action).is_ok());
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
                Err(Denied::SignIn) => prop_assert!(false, "a user is never told to sign in"),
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
