//! Local CLI uses the same settings/identity/expiry policy as the settings UI.
use super::manager::{unix_now, ApprovalManager};

const USAGE: &str = "usage: himind-agent approval ownership | approval profile [<standard|full_access> [--confirmed] [--duration-seconds <0|3600|10800|86400>]] | approval scope <request <contract.json>|status <id>|revoke <id>>";

#[derive(Debug, PartialEq, Eq)]
struct ProfileChange {
    profile: String,
    confirmed: bool,
    duration: Option<u64>,
}

fn parse(arguments: &[String]) -> Result<Option<ProfileChange>, String> {
    let Some((action, arguments)) = arguments.split_first() else {
        return Err(USAGE.into());
    };
    if action != "profile" {
        return Err(USAGE.into());
    }
    let Some((profile, options)) = arguments.split_first() else {
        return Ok(None);
    };
    let mut change = ProfileChange {
        profile: profile.clone(),
        confirmed: false,
        duration: None,
    };
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--confirmed" if !change.confirmed => change.confirmed = true,
            "--duration-seconds" if change.duration.is_none() => {
                change.duration = Some(
                    options
                        .next()
                        .ok_or(USAGE)?
                        .parse::<u64>()
                        .map_err(|_| USAGE)?,
                );
            }
            _ => return Err(USAGE.into()),
        }
    }
    Ok(Some(change))
}

pub(crate) fn run(arguments: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if arguments.first().map(String::as_str) == Some("scope") {
        let manager = ApprovalManager::global();
        let value = match &arguments[1..] {
            [action, path] if action == "request" => {
                let contract = serde_json::from_slice(&std::fs::read(path)?)?;
                manager.request_scope(contract)?
            }
            [action, id] if action == "status" => manager.scope_status(id)?,
            [action, id] if action == "revoke" => {
                manager.revoke_scope(id)?;
                manager.scope_status(id)?
            }
            _ => return Err(USAGE.into()),
        };
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    let change = parse(arguments)?;
    let manager = ApprovalManager::global();
    if let Some(change) = change {
        manager.update_profile_with_duration(&change.profile, change.confirmed, change.duration)?;
        manager.add_log(
            "warn",
            &format!("通过本机 CLI 调整审批档位: {}", change.profile),
        );
    }
    let settings = manager.get_settings();
    let valid = settings.risk_acknowledgement_valid(unix_now());
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "profile": settings.profile,
            "risk_acknowledged": valid,
            "risk_acknowledged_duration_seconds": settings.risk_acknowledged_duration_seconds,
            "effective_full_access": manager.is_full_access(),
            "pending_count": manager.list_pending().len(),
        }))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).into()).collect()
    }

    #[test]
    fn profile_cli_keeps_confirmation_and_duration_explicit() {
        assert_eq!(parse(&args(&["profile"])).unwrap(), None);
        assert_eq!(
            parse(&args(&[
                "profile",
                "full_access",
                "--confirmed",
                "--duration-seconds",
                "0"
            ]))
            .unwrap(),
            Some(ProfileChange {
                profile: "full_access".into(),
                confirmed: true,
                duration: Some(0)
            })
        );
        assert!(
            !parse(&args(&["profile", "full_access"]))
                .unwrap()
                .unwrap()
                .confirmed
        );
        for input in [
            vec![],
            vec!["other"],
            vec!["profile", "full_access", "--force"],
            vec!["profile", "full_access", "--confirmed", "--confirmed"],
            vec!["profile", "full_access", "--duration-seconds"],
            vec!["profile", "full_access", "--duration-seconds", "-1"],
            vec![
                "profile",
                "full_access",
                "--duration-seconds",
                "0",
                "--duration-seconds",
                "3600",
            ],
        ] {
            assert!(parse(&args(&input)).is_err(), "{input:?}");
        }
    }
}
