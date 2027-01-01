//! The [`Messenger`] calls of the test messenger.

use push_sdk::FileSource;

use super::*;

#[async_trait::async_trait]
impl Messenger for TestMessenger {
    fn audit(&self, conversation: ConversationId) -> Option<Option<AuditDisclosure>> {
        self.lock().audit.conversations.get(&conversation).copied()
    }

    fn audit_status(&self) -> Option<AuditSelf> {
        self.lock().audit.status
    }

    fn me(&self) -> UserId {
        self.me
    }

    fn outgoing(&self) -> &Outgoing {
        &self.outgoing
    }

    async fn owner(&self) -> Result<UserId, SdkError> {
        Ok(self.owner)
    }

    async fn direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        // The same OpenDirect as the agent's actions: only the owner is never gated.
        if peer == self.owner {
            return Ok(self.conversation_with(peer));
        }
        self.open_direct(peer).await
    }

    async fn existing_direct(&self, peer: UserId) -> Result<Option<ConversationId>, SdkError> {
        match self.failure("existing_direct") {
            Some(error) => Err(error),
            None => Ok(self.lock().conversations.get(&peer).copied()),
        }
    }

    async fn is_direct(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        self.scripted_kind(conversation, peer).await
    }

    async fn chats(&self) -> Result<Vec<(ConversationId, i64)>, SdkError> {
        if let Some(error) = self.failure("chats") {
            return Err(error);
        }
        Ok(self.scripted_chats())
    }

    async fn texts_in(&self, id: ConversationId, at: Range) -> Result<Vec<Message>, SdkError> {
        self.held("history").await;
        self.scripted_history(id, at).await
    }

    fn send_rich(&self, conversation: ConversationId, body: &str) -> Result<ClientMsgId, SdkError> {
        check_rich(body)?;
        if let Some(error) = self.failure("send_rich") {
            return Err(error);
        }
        let id = self
            .outgoing
            .send(conversation, || self.new_message(conversation))?;
        self.record(Call::SendRich {
            conversation,
            id,
            body: body.to_owned(),
        });
        let stamp = self.trail.correlation();
        self.lock().stamps.push(stamp);
        let refusal = {
            let mut recorded = self.lock();
            (!recorded.refusals.is_empty()).then(|| recorded.refusals.remove(0))
        };
        self.stored(conversation, id, MessageKind::Rich, body, refusal);
        Ok(id)
    }

    fn edit_rich(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Result<ClientMsgId, SdkError> {
        check_rich(body)?;
        if let Some(error) = self.failure("edit_rich") {
            return Err(error);
        }
        self.outgoing.wrote();
        self.record(Call::EditRich {
            conversation,
            id,
            body: body.to_owned(),
        });
        self.edited(conversation, id, body);
        Ok(self.last_edit())
    }

    fn send_text(&self, conversation: ConversationId, text: &str) -> Result<ClientMsgId, SdkError> {
        let id = self
            .outgoing
            .send(conversation, || self.new_message(conversation))?;
        self.record(Call::SendText {
            conversation,
            id,
            text: text.to_owned(),
        });
        {
            let mut recorded = self.lock();
            let stated = recorded.approvals_off;
            recorded.stated.push(stated);
        }
        let refusal = self.failure("text");
        self.stored(conversation, id, MessageKind::Text, text, refusal);
        Ok(id)
    }

    fn state_approvals(&self, are_off: bool) {
        self.lock().approvals_off = Some(are_off);
    }

    async fn asked_in_text(&self) {
        self.lock().asked += 1;
    }

    async fn work_finished(&self) {
        self.lock().ends += 1;
    }

    fn mark_read(&self, conversation: ConversationId, seq: i64) -> Result<(), SdkError> {
        self.record_read(conversation, seq)
    }

    async fn activity(
        &self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) -> Result<(), SdkError> {
        self.record(Call::Activity {
            conversation,
            state,
            label: label.map(str::to_owned),
        });
        Ok(())
    }

    async fn profile(&self) -> Option<(String, String)> {
        Some(("Coda on Devbox".into(), "coda-devbox".into()))
    }

    async fn owner_name(&self) -> Option<(String, String)> {
        Some(("Test Owner".into(), "test-owner".into()))
    }

    async fn reconnect(&self) -> Result<(), SdkError> {
        self.record(Call::Reconnect);
        Ok(())
    }

    async fn contact_state(&self, user: UserId) -> Result<ContactState, SdkError> {
        self.scripted_relationship(user).await
    }

    async fn lookup(&self, handle: &str) -> Result<Peer, SdkError> {
        self.held("lookup").await;
        self.record(Call::Lookup {
            handle: handle.to_owned(),
        });
        if let Some(error) = self.failure("lookup") {
            return Err(error);
        }
        let known = self.lock().users.get(handle).cloned();
        let mut peer = known.ok_or_else(|| server_error("not_found"))?;
        // As the server: this answer never says that somebody is a session.
        peer.is_session = false;
        peer.connected_since_ms = None;
        Ok(peer)
    }

    async fn peers(&self, users: Vec<UserId>) -> Result<Vec<Peer>, SdkError> {
        self.record(Call::Peers {
            users: users.clone(),
        });
        self.scripted_profiles(&users).await
    }

    async fn request_contact(&self, user: UserId) -> Result<ContactState, SdkError> {
        self.record(Call::RequestContact { user });
        if let Some(error) = self.failure("request_contact") {
            return Err(error);
        }
        let mut recorded = self.lock();
        let state = recorded
            .contacts
            .entry(user)
            .or_insert(ContactState::RequestedOut);
        Ok(*state)
    }

    async fn open_direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        self.record(Call::OpenDirect { peer });
        if let Some(error) = self.failure("open_direct") {
            return Err(error);
        }
        {
            let recorded = self.lock();
            if let Some(error) = recorded
                .chats_gate
                .as_ref()
                .filter(|_| !recorded.conversations.contains_key(&peer))
            {
                return Err(error.clone());
            }
        }
        Ok(self.opened_direct(peer))
    }

    async fn is_group_member(&self, group: ConversationId) -> Result<bool, SdkError> {
        Ok(self.lock().groups.contains(&group))
    }

    async fn create_group(
        &self,
        title: &str,
        members: Vec<UserId>,
    ) -> Result<ConversationId, SdkError> {
        self.record(Call::CreateGroup {
            title: title.to_owned(),
            members,
        });
        if let Some(error) = self.failure("create_group") {
            return Err(error);
        }
        Ok(self.add_group())
    }

    async fn add_members(&self, group: ConversationId, users: Vec<UserId>) -> Result<(), SdkError> {
        self.record(Call::AddMembers { group, users });
        match self.failure("add_members") {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn agent_settings(&self) -> Result<AgentSettings, SdkError> {
        self.record(Call::AgentSettings);
        if let Some(error) = self.failure("agent_settings") {
            return Err(error);
        }
        Ok(self.settings_now())
    }

    async fn download_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        self.record(Call::DownloadAttachment {
            message,
            attachment,
        });
        let hold = self.lock().download_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        if let Some(error) = self.failure("download_attachment") {
            return Err(error);
        }
        match self.lock().image_scans.get(&attachment) {
            Some(ScanState::Pending) => return Err(server_error("scan_pending")),
            Some(ScanState::Quarantined) => return Err(server_error("blocked_content")),
            _ => {}
        }
        self.lock()
            .attachments
            .get(&attachment)
            .cloned()
            .ok_or_else(|| server_error("not_found"))
    }

    async fn send_images(
        &self,
        conversation: ConversationId,
        images: Vec<ImageUpload>,
        caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        self.record(Call::SendImages {
            conversation,
            images,
            caption: caption.to_owned(),
        });
        self.outgoing.came(conversation, None);
        if let Some(error) = self.failure("send_images") {
            return Err(error);
        }
        let id = self.new_message(conversation)?;
        self.stored(conversation, id, MessageKind::Text, caption, None);
        self.tell_queued(id).await
    }

    async fn save_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
        directory: &Path,
    ) -> Result<PathBuf, SdkError> {
        self.record(Call::SaveAttachment {
            message,
            attachment,
            directory: directory.to_owned(),
        });
        let hold = self.lock().download_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        match self.failure("save_attachment") {
            Some(error) => Err(error),
            None => self.save(attachment, directory),
        }
    }

    async fn scan_state(
        &self,
        _conversation: ConversationId,
        _seq: i64,
        attachment: AttachmentId,
    ) -> Option<ScanState> {
        let recorded = self.lock();
        let file = recorded.files.get(&attachment).map(|file| file.scan);
        file.or_else(|| recorded.image_scans.get(&attachment).copied())
    }

    fn max_file_bytes(&self) -> Option<u64> {
        self.lock().max_file_bytes
    }

    async fn send_files(
        &self,
        conversation: ConversationId,
        files: Vec<OutgoingFile>,
        caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        let id = self.new_message(conversation)?;
        let read = |file: &OutgoingFile| match &file.source {
            FileSource::Path(path) => std::fs::read(path).unwrap_or_default(),
            FileSource::Bytes(bytes) => bytes.clone(),
        };
        self.outgoing.came(conversation, None);
        self.lock().sent_bytes.extend(files.iter().map(read));
        self.record(Call::SendFiles {
            id,
            conversation,
            files,
            caption: caption.to_owned(),
        });
        if let Some(error) = self.failure("send_files") {
            return Err(error);
        }
        let refusal = self.failure("upload");
        self.stored(conversation, id, MessageKind::Text, caption, refusal);
        self.tell_queued(id).await
    }

    async fn other_sessions(&self) -> Result<Vec<push_sdk::OtherSession>, SdkError> {
        self.record(Call::OtherSessions);
        if let Some(error) = self.failure("other_sessions") {
            return Err(error);
        }
        let sessions = self.lock().sessions.clone();
        sessions.ok_or_else(|| super::server_error("not_found"))
    }

    async fn outgoing_actions(&self) -> Result<Vec<OutgoingAction>, SdkError> {
        self.record(Call::OutgoingActions);
        if let Some(error) = self.failure("outgoing_actions") {
            return Err(error);
        }
        Ok(self.lock().outgoing.clone())
    }
}
