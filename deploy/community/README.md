# Community deployment

The public comparison service at https://community.openprojectx.org runs the same CI-tested Rust binary as enterprise, with an independent release symlink. Only the community profile is accepted by the comparison app. The existing universal APK can also use this origin. No enterprise database, notification token, signing-in credentials or object storage settings are inherited.

## Host provisioning

Use the pinned host key from deploy/known_hosts. The target already runs PostgreSQL 18, Stalwart, nginx and the ntfy executable. Provision the DNS-only A record and a standalone Certbot certificate for community.openprojectx.org first. Copy deploy/community and deploy/grants.sql together to a root-only staging directory. Run these commands as the host administrator.

1. For a fresh database run `bash deploy/community/database`. It checks for name collisions, creates the application owner and runtime, limits connection access and adds the two pg_hba rules. Keep the matching pg-vm app declaration. Never overwrite an existing server.env or rotate its master key as part of a release.
2. Run `python3 -I deploy/community/mail.py` to provision the dedicated SMTP submission identity and verify its TLS login. The credentials stay under /etc/tg-community. No end-user mailbox is required for service administration.
3. Run `bash deploy/community/install` to pin the already deployed CI artifact, apply migrations as community_owner and roll the two application processes. The private notification broker listens on 18085. The app listens on 18084. Both bind only to loopback.
4. Run `bash deploy/community/ingress` and then `bash deploy/community/verify`. The verification checks both HTTPS sites. The community site blocks enterprise login, internal health and metrics and applies an extra rate limit to delivery requests.
5. From pg-vm provision encrypted backups with `age-keygen -y /path/to/community-identity | ./deploy backup community`. Store the private key separately from the VM. Back up the application secrets independently. Confirm the community restore drill succeeds.

The installer is an explicit operator rollout. Deploying enterprise does not change the community executable. Keep the previous release for rollback. Do not downgrade the schema. The two processes share one machine and one PostgreSQL cluster.

## Accounts

The email flow creates an account or signs in to the existing identity. To provision an invitation instead, run the following in a private root terminal on the host and transfer its output through a password manager.

```sh
runuser -u community_owner -- env DATABASE_URL='postgresql:///community?host=/var/run/postgresql&user=community_owner' TG_PROFILE=community /opt/tg-community/current/tg-rs invite USERNAME
```

Use a lowercase handle with letters, digits and underscores, starting with a letter. Keep the member_ prefix reserved. The returned key is a reusable secret. The service advertises SMS only after provisioning a gateway. Do not reuse the enterprise bucket for attachments.
