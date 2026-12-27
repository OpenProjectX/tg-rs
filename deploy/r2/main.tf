terraform {
  required_version = ">= 1.6"
  required_providers {
    cloudflare = {
      source  = "cloudflare/cloudflare"
      version = "5.30.0"
    }
  }
}

variable "account_id" {
  type = string
  validation {
    condition     = can(regex("^[a-f0-9]{32}$", var.account_id))
    error_message = "Provide the 32-character Cloudflare account ID."
  }
}

variable "bucket_name" {
  type    = string
  default = "openprojectx-tg-attachments"
}

resource "cloudflare_r2_bucket" "attachments" {
  account_id    = var.account_id
  name          = var.bucket_name
  location      = "WEUR"
  storage_class = "Standard"

  lifecycle {
    prevent_destroy = true
  }
}

output "bucket" {
  value = cloudflare_r2_bucket.attachments.name
}

output "endpoint" {
  value     = "https://${var.account_id}.r2.cloudflarestorage.com"
  sensitive = true
}

resource "cloudflare_r2_managed_domain" "attachments" {
  account_id  = var.account_id
  bucket_name = cloudflare_r2_bucket.attachments.name
  enabled     = false

  lifecycle {
    prevent_destroy = true
  }
}
