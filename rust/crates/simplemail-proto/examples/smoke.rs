use std::{collections::HashMap, sync::Arc};

use simplemail_proto::{
    Result,
    account::{AccountBudget, DirectAccount, DirectConfig},
    profiles,
    transport::Proxy,
};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [flag, id] = args.as_slice() else {
        return Err("usage: smoke --account qq|163|icloud".into());
    };
    let prefix = match (flag.as_str(), id.as_str()) {
        ("--account", "qq") => "QQ",
        ("--account", "163") => "NETEASE_163",
        ("--account", "icloud") => "ICLOUD",
        _ => return Err("usage: smoke --account qq|163|icloud".into()),
    };
    let profile = profiles::find(id).ok_or("unknown provider")?;
    let input =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.env.local"))
            .map_err(|err| format!("cannot read repository .env.local: {err}"))?;
    let values: HashMap<_, _> = input
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            line.split_once('=')
        })
        .collect();
    let value = |field: &str| {
        values
            .get(format!("{prefix}_{field}").as_str())
            .copied()
            .unwrap_or_default()
    };
    let email = value("EMAIL");
    let password = value("APP_PASSWORD");
    if email.is_empty() || password.is_empty() {
        return Err(format!("fill {prefix}_EMAIL and {prefix}_APP_PASSWORD in .env.local").into());
    }
    let proxy = Proxy::from_url(value("PROXY"))?;
    let account = DirectAccount::new(
        DirectConfig::preset(profile, email.into(), password.into(), proxy),
        Arc::new(AccountBudget::new(profile.connection_limit)),
    )?;
    for folder in account.folders().await? {
        println!("Folder: {}", folder.name);
    }
    println!(
        "INBOX: {} recent headers",
        account.headers("INBOX").await?.len()
    );
    let receipt = account.send_test().await?;
    println!("{}: {} Sent copy", receipt.message_id, receipt.copies);
    Ok(())
}
