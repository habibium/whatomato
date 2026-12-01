use serde_json::Value;

use crate::{
    api::{self, ToolReply},
    args::DEFAULT_SERVER,
    failure::Failure,
    store::{Credential, Store},
};

pub struct Session {
    server: String,
    token: String,
    saved: Option<Credential>,
}

impl Session {
    pub fn resolve(
        server: Option<&str>,
        token: Option<&str>,
        store: &Store,
    ) -> Result<Self, Failure> {
        if let Some(token) = token {
            let server = match server {
                Some(server) => api::origin(server),
                None => store
                    .load()?
                    .map_or_else(|| DEFAULT_SERVER.to_owned(), |saved| saved.server),
            };
            return Ok(Self {
                server,
                token: token.to_owned(),
                saved: None,
            });
        }
        let Some(mut saved) = store.load()? else {
            return Err(Failure::SignedOut(
                "You aren't signed in. Run `whatomato login`, or pass --token.".into(),
            ));
        };
        if let Some(server) = server {
            saved.server = api::origin(server);
        }
        let token = saved.access_token.clone();
        Ok(Self {
            server: saved.server.clone(),
            token,
            saved: Some(saved),
        })
    }

    pub async fn call(
        &mut self,
        store: &Store,
        name: &str,
        arguments: &Value,
    ) -> Result<ToolReply, Failure> {
        if let Some(saved) = &self.saved
            && api::due(saved)
        {
            self.refresh(store).await?;
        }
        if let Ok(reply) = api::call_tool(&self.server, &self.token, name, arguments).await? {
            return Ok(reply);
        }
        if self.saved.is_none() {
            return Err(Failure::SignedOut(
                "The access key was refused. Check --token.".into(),
            ));
        }
        self.refresh(store).await?;
        if let Ok(reply) = api::call_tool(&self.server, &self.token, name, arguments).await? {
            return Ok(reply);
        }
        Err(Failure::SignedOut(
            "The sign-in was refused. Run `whatomato login` again.".into(),
        ))
    }

    async fn refresh(&mut self, store: &Store) -> Result<(), Failure> {
        let Some(saved) = &self.saved else {
            return Err(Failure::SignedOut("Sign in again.".into()));
        };
        let refreshed = match api::refresh(saved).await {
            Ok(credential) => credential,
            Err(failure) => {
                store.delete()?;
                return Err(failure);
            }
        };
        store.save(&refreshed)?;
        self.token.clone_from(&refreshed.access_token);
        self.server.clone_from(&refreshed.server);
        self.saved = Some(refreshed);
        Ok(())
    }
}
