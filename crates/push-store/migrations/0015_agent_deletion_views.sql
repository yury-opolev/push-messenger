-- Separate from deleted_user: old deliveries recorded tombstones but did not hide chats.
CREATE TABLE messaging.agent_deletion_view_applied (
    user_id uuid PRIMARY KEY REFERENCES messaging.deleted_user(user_id)
);
