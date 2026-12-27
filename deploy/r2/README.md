# Private R2 attachments

Terraform manages the bucket and keeps its managed r2.dev domain disabled. No custom domain or public attachment endpoint is needed. The deployed bucket is openprojectx-tg-attachments. WEUR is a location hint, without a jurisdiction guarantee. Keep the local state private and backed up. Never apply against an existing deployment from an empty state. Restore the saved state or import the existing resources first.

Set TF_VAR_account_id to the Cloudflare account ID and CLOUDFLARE_API_TOKEN through a secret manager with R2 configuration permissions. Use a dedicated administrative shell. Run in this directory.

```bash
terraform init -lockfile=readonly
terraform fmt -check
terraform validate
terraform plan -out=attachments.tfplan
terraform apply attachments.tfplan
terraform plan -detailed-exitcode
```

For inspection, select the same account in the authenticated Cloudflare CLI.

```bash
export CLOUDFLARE_ACCOUNT_ID="$TF_VAR_account_id"
cloudflare r2 buckets list --name-contains openprojectx-tg-attachments
cloudflare r2 buckets domains managed get openprojectx-tg-attachments
```

Provision a separate [R2 S3 credential](https://developers.cloudflare.com/r2/api/tokens/) restricted to object read and write on this bucket only. The server has no Cloudflare management token. Keep the S3 credentials outside Terraform state, GitHub and Git. For this systemd deployment put these variables in /etc/tg-rs/r2.env, owned by root with mode 0600.

```text
TG_BUCKET=openprojectx-tg-attachments
TG_S3_ENDPOINT=https://ACCOUNT_ID.r2.cloudflarestorage.com
TG_S3_REGION=auto
TG_S3_KEY=ACCESS_KEY_ID
TG_S3_SECRET=SECRET_ACCESS_KEY
```

Restart tg-rs and verify authenticated upload and download before revoking a previous credential. The private object key is generated server-side. Clients access files via /v1/files after membership checks. Object storage and PostgreSQL are separate systems. Reconcile abandoned uploads and back up both. Do not add a blanket expiry rule that would remove live attachments.
