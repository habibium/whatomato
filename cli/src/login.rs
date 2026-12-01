use std::time::Duration;

use chrono::{TimeDelta, Utc};

use crate::{
    api::{self, Poll},
    failure::Failure,
    store::{Credential, Store},
};

pub async fn login(server: &str, store: &Store, open_browser: bool) -> Result<(), Failure> {
    let server = api::origin(server);
    let metadata = api::metadata(&server).await?;
    let issuer = api::origin(&metadata.issuer);
    let client_id = format!("{issuer}/oauth/cli.json");
    let resource = format!("{issuer}/mcp");
    let started = api::start_device(
        &metadata.device_authorization_endpoint,
        &client_id,
        &resource,
    )
    .await?;
    println!("{}", started.verification_uri_complete);
    println!("Code: {}", started.user_code);
    if open_browser && let Err(error) = webbrowser::open(&started.verification_uri_complete) {
        println!("Open the link above. A browser didn't open ({error}).");
    }
    let drafted = Credential {
        server: server.clone(),
        client_id,
        token_endpoint: metadata.token_endpoint.clone(),
        revocation_endpoint: metadata.revocation_endpoint,
        resource,
        access_token: String::new(),
        refresh_token: String::new(),
        expires_at: Utc::now(),
    };
    let deadline =
        Utc::now() + TimeDelta::seconds(i64::try_from(started.expires_in).unwrap_or(600));
    let mut interval = started.interval;
    loop {
        if Utc::now() > deadline {
            return Err(Failure::Message(
                "The code expired. Run login again.".into(),
            ));
        }
        if interval > 0 {
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
        match api::poll_device(
            &metadata.token_endpoint,
            &drafted.client_id,
            &started.device_code,
            &drafted,
            interval,
        )
        .await?
        {
            Poll::Pending { interval: next } => {
                interval = if next == 0 { 5 } else { next };
            }
            Poll::SlowDown { interval: next } => interval = next,
            Poll::Denied => {
                return Err(Failure::Message("You didn't allow the sign-in.".into()));
            }
            Poll::Expired => {
                return Err(Failure::Message(
                    "The code expired. Run login again.".into(),
                ));
            }
            Poll::Tokens(credential) => {
                store.save(&credential)?;
                println!("Signed in to {server}.");
                return Ok(());
            }
        }
    }
}

pub async fn logout(
    server: Option<&str>,
    token: Option<&str>,
    store: &Store,
) -> Result<(), Failure> {
    if let Some(token) = token {
        let server = api::origin(server.unwrap_or(crate::args::DEFAULT_SERVER));
        let metadata = api::metadata(&server).await?;
        api::revoke(&metadata.revocation_endpoint, token).await?;
        println!("Revoked the access key.");
        return Ok(());
    }
    let Some(credential) = store.load()? else {
        return Err(Failure::SignedOut(
            "You aren't signed in. Run `whatomato login`.".into(),
        ));
    };
    api::revoke(&credential.revocation_endpoint, &credential.refresh_token).await?;
    store.delete()?;
    println!("Signed out of {}.", credential.server);
    Ok(())
}
