//! What the account's groups are called, kept in memory only

use std::{collections::HashMap, time::Duration};

use tokio::{sync::Mutex, time::Instant};

use super::supervisor::Group;

/// WhatsApp is asked at most this often, however many messages an agent sends or has refused
const FRESH_FOR: Duration = Duration::from_mins(1);

#[derive(Default)]
struct Known {
    names: HashMap<String, String>,
    fresh_until: Option<Instant>,
}

/// One account's group names
#[derive(Default)]
pub struct GroupNames(Mutex<Known>);

impl GroupNames {
    /// The name of the group `id`, from memory while that's fresh, else from what `list` gives.
    /// `list` gives `None` when WhatsApp didn't answer, which leaves the names known before.
    pub(super) async fn find(
        &self,
        id: &str,
        list: impl Future<Output = Option<Vec<Group>>> + Send,
    ) -> Option<String> {
        // Held while asking, so calls at the same moment share one answer
        let mut known = self.0.lock().await;
        if known
            .fresh_until
            .is_none_or(|until| until <= Instant::now())
        {
            if let Some(groups) = list.await {
                known.names = groups
                    .into_iter()
                    .filter(|group| !group.name.trim().is_empty())
                    .map(|group| (group.id, group.name))
                    .collect();
            }
            known.fresh_until = Some(Instant::now() + FRESH_FOR);
        }
        known.names.get(id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use std::future::{Ready, poll_fn, ready};

    use super::*;

    const ID: &str = "120363021033254949@g.us";

    fn named(name: &str) -> Ready<Option<Vec<Group>>> {
        ready(Some(vec![Group {
            id: ID.into(),
            name: name.into(),
        }]))
    }

    fn unasked() -> impl Future<Output = Option<Vec<Group>>> {
        poll_fn(|_| panic!("WhatsApp was asked while the names were fresh"))
    }

    #[tokio::test(start_paused = true)]
    async fn whatsapp_is_asked_once_until_the_names_are_old() {
        let names = GroupNames::default();
        assert_eq!(
            names.find(ID, named("Family")).await.as_deref(),
            Some("Family")
        );
        assert_eq!(names.find(ID, unasked()).await.as_deref(), Some("Family"));
        assert_eq!(names.find("other@g.us", unasked()).await, None);

        tokio::time::advance(FRESH_FOR).await;
        assert_eq!(names.find(ID, named("Home")).await.as_deref(), Some("Home"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_keeps_the_known_names_and_isnt_asked_for_again_at_once() {
        let names = GroupNames::default();
        assert_eq!(names.find(ID, ready(None)).await, None);
        assert_eq!(names.find(ID, unasked()).await, None);

        tokio::time::advance(FRESH_FOR).await;
        names.find(ID, named("Family")).await;
        tokio::time::advance(FRESH_FOR).await;
        assert_eq!(names.find(ID, ready(None)).await.as_deref(), Some("Family"));
    }

    #[tokio::test]
    async fn a_group_without_a_name_has_none() {
        assert_eq!(GroupNames::default().find(ID, named(" ")).await, None);
    }
}
