-- push-audit's roles for the bundled PostgreSQL, never a superuser. Run once, as the
-- bootstrap superuser, against the database `postgres`, by the init script
-- `30-push-audit.sh` of the chart (templates/postgres-init.yaml). It needs two psql
-- variables, `login_password` and `owner_password`. A test runs it on a new server.
-- The login drains push_messaging (message-svc grants it the audit outbox) and writes the
-- hot database, which an owner role of its own holds, so the service never owns what it
-- writes. It cannot connect to push_auth or push_worker: the earlier scripts revoked
-- PUBLIC there.
CREATE ROLE push_audit_writer NOLOGIN;
CREATE ROLE push_audit_export NOLOGIN;
CREATE ROLE push_audit_maintenance NOLOGIN;
CREATE ROLE push_audit_keys NOLOGIN;
CREATE ROLE push_audit LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT PASSWORD :'login_password';
CREATE ROLE push_audit_owner LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD :'owner_password';
GRANT push_audit_writer, push_audit_export, push_audit_maintenance, push_audit_keys TO push_audit;
CREATE DATABASE push_audit OWNER push_audit_owner;
REVOKE ALL ON DATABASE push_audit FROM PUBLIC;
GRANT CONNECT ON DATABASE push_audit TO push_audit;
GRANT CONNECT ON DATABASE push_messaging TO push_audit;
