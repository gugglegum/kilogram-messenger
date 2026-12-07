use super::*;
use kilogram_runtime_ipc::{
    account3::{
        Client3,
        preview::{Nonce, Reply, Request, Source, Target, Ticket},
    },
    ordered2::id,
};

/// A capability to request only the file captured by the current card.
/// The descriptor and its key never leave the account runtime.
pub struct ImageAccess {
    source: Source,
    client: Client3,
    stop: Arc<AtomicBool>,
}

impl ImageAccess {
    pub fn source(&self) -> Source {
        self.source
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub async fn begin(&self, nonce: Nonce) -> Result<Reply> {
        ensure!(!self.stopping(), "Аккаунт закрывается");
        self.client
            .image_preview(Request::Begin {
                nonce,
                source: self.source,
            })
            .await
    }

    pub async fn read(&self, ticket: Ticket, offset: u32) -> Result<Reply> {
        ensure!(!self.stopping(), "Аккаунт закрывается");
        self.client
            .image_preview(Request::Read { ticket, offset })
            .await
    }

    pub async fn seal(&self, ticket: Ticket) -> Result<Reply> {
        ensure!(!self.stopping(), "Аккаунт закрывается");
        self.client.image_preview(Request::Seal { ticket }).await
    }

    pub async fn cancel(&self, nonce: Nonce) -> Result<Reply> {
        self.client.image_preview(Request::Cancel { nonce }).await
    }
}

impl Port {
    pub(in crate::peer_chat) fn set_image_client(&self, client: Client3) -> Result<()> {
        *self
            .image_client
            .lock()
            .map_err(|_| anyhow::anyhow!("Локальный просмотр недоступен"))? = Some(client);
        Ok(())
    }
}

impl AppHandle {
    pub(super) fn image_access(&self, source: Source) -> Result<ImageAccess> {
        self.ui.check_open()?;
        let client = self
            .port
            .image_client
            .try_lock()
            .ok()
            .and_then(|value| value.clone())
            .context("Локальный просмотр недоступен")?;
        Ok(ImageAccess {
            source,
            client,
            stop: self.ui.stop.clone(),
        })
    }

    pub fn direct_image(
        &self,
        shown: &PresentedTarget,
        event: &str,
        card: &FileCard,
    ) -> Result<ImageAccess> {
        self.scope(&shown.offer.scope)?;
        let target = &shown.offer.target;
        ensure!(
            shown.frame != 0 && self.ui.prompts.selection.is_current(target),
            "Переписка изменилась"
        );
        let current = self.file_status(shown).context("Карточка обновляется")?;
        ensure!(
            current
                .records
                .iter()
                .any(|copy| copy.event.as_deref() == Some(event)
                    && card.event.as_deref() == Some(event)
                    && copy.object == card.object
                    && copy.attachment == card.attachment
                    && copy.revision == card.revision
                    && matches!(
                        copy.state.as_str(),
                        "verified" | "delivered" | "in-flight" | "peer-verified"
                    )),
            "Проверенная копия изменилась"
        );
        self.image_access(Source {
            target: Target::Direct {
                relationship: target.binding.context.relationship,
                context: target.binding.context.context,
            },
            event: id(event)?,
            object: id(&card.object)?,
            attachment: id(&card.attachment)?,
            revision: card.revision,
        })
    }

    pub fn room_image(
        &self,
        shown: &PresentedGroup,
        event: &str,
        card: &GroupFile,
    ) -> Result<ImageAccess> {
        self.scope(&shown.scope)?;
        let groups = self
            .port
            .groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группа обновляется"))?;
        ensure!(groups.current(shown), "Переписка изменилась");
        drop(groups);
        ensure!(
            matches!(card.status.as_str(), "verified" | "local"),
            "Проверенная копия изменилась"
        );
        self.image_access(Source {
            target: Target::Room {
                group: id(&shown.card.id)?,
                head: shown.card.head,
            },
            event: id(event)?,
            object: id(card.object.as_deref().context("Копия недоступна")?)?,
            attachment: id(card
                .attachment
                .as_deref()
                .context("Описание вложения недоступно")?)?,
            revision: card.revision.context("Копия недоступна")?,
        })
    }
}
