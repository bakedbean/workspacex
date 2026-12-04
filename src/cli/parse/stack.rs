//! `wsx stack …`: stacked-PR layers.

use super::{Args, parse_read_flags};
use crate::cli::action::CliAction;
use crate::error::{Error, Result};

pub(in crate::cli) fn parse_stack(it: &mut Args) -> Result<CliAction> {
    match it.next().as_deref() {
        Some("restack") => {
            let f = parse_read_flags(it, "stack restack [--workspace <repo>/<slug>]", false)?;
            Ok(CliAction::StackRestack {
                workspace: f.workspace,
            })
        }
        Some(other) => Err(Error::Usage {
            group: None,
            msg: format!("unknown stack subcommand: {other}"),
        }),
        None => Err(Error::Usage {
            group: None,
            msg: "missing stack subcommand".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::action::CliAction;
    use crate::cli::parse_args;
    use crate::error::Error;

    fn parse(args: &[&str]) -> crate::error::Result<CliAction> {
        let mut v = vec!["wsx".to_string()];
        v.extend(args.iter().map(|s| s.to_string()));
        parse_args(v)
    }

    #[test]
    fn stack_restack_parses() {
        assert!(matches!(
            parse(&["stack", "restack"]).unwrap(),
            CliAction::StackRestack { workspace: None }
        ));
    }

    #[test]
    fn stack_restack_with_workspace() {
        match parse(&["stack", "restack", "--workspace", "r/a"]).unwrap() {
            CliAction::StackRestack { workspace } => assert_eq!(workspace.as_deref(), Some("r/a")),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn stack_unknown_subcommand_errs() {
        for argv in [
            &["stack"][..],
            &["stack", "bogus"][..],
            &["stack", "restack", "--json"][..],
        ] {
            let e = parse(argv);
            assert!(matches!(e, Err(Error::Usage { .. })), "{argv:?}: {e:?}");
        }
    }
}
