//! `porthole logout`: end the refresh token in HA and forget the registration here.
//!
//! The device stays in Home Assistant (with its entities' history) until it's deleted there:
//! Settings → Devices & services → Mobile App. Its webhook keeps working until then, so the credentials are
//! deleted here whatever HA says.

use crate::login::reload_agent;
use crate::registration::Saved;
use crate::store::Store;
use anyhow::Result;
use porthole_core::config::Config;
use porthole_core::ha::{auth, http_client, server};
use porthole_core::paths::Paths;

pub async fn logout(paths: &Paths, config: &Config) -> Result<()> {
    let Some(saved) = Saved::load(&paths.config_dir)? else {
        println!("Not signed in.");
        return Ok(());
    };
    let store = Store::open(saved.store, &paths.config_dir);
    match store.load().await {
        Ok(Some(credentials)) => {
            let http = http_client()?;
            let base = server::pick(&http, &config.server)
                .await
                .unwrap_or_else(|| saved.server.clone());
            match auth::revoke(&http, &base, &credentials.refresh_token).await {
                Ok(()) => println!("Signed out of Home Assistant at {base}."),
                Err(e) => println!(
                    "Couldn't reach Home Assistant to end the sign-in ({e}); remove it there under your profile's Security tab."
                ),
            }
        }
        Ok(None) => {}
        Err(e) => println!("Couldn't read the credentials ({e:#}); removing what's left."),
    }
    store.delete().await?;
    Saved::remove(&paths.config_dir)?;
    println!(
        "Forgot the registration of {:?}. The device stays in Home Assistant until you delete it there \
         (Settings → Devices & services → Mobile App).",
        saved.device_name
    );
    reload_agent().await;
    Ok(())
}
