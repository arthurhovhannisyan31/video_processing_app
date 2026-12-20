#!/bin/bash

set -e

DOMAIN="api.videoprocessing.app"

# Run from the directory holding docker-compose.prod.yml and the configs
cd "$(dirname "$0")"

# Recreate file storage, so changes to garage.toml and the storage limit apply.
# Files, keys and settings live in volumes and are kept
docker compose --file docker-compose.prod.yml up -d --force-recreate garage garage-setup

# Pull and (re)start the backend for the IMAGE_TAG written to .env
docker compose --file docker-compose.prod.yml pull backend
docker compose --file docker-compose.prod.yml up -d backend

# Expose the .well-known/acme-challenge/ directory so Let's Encrypt can verify the domain.

cp nginx.certbot.conf nginx.conf

# Start services including certbot and nginx
docker compose --file docker-compose.prod.yml up -d nginx

# Trigger a request to Let's Encrypt using the Certbot container via the webroot method
docker compose --file docker-compose.prod.yml run --rm certbot certonly --webroot --webroot-path=/var/www/certbot --no-eff-email --non-interactive --agree-tos --register-unsafely-without-email -d "${DOMAIN}"

# Restore production nginx configuration to use generated ssl certificates from linked volumes
cp nginx.prod.conf nginx.conf

# Recreate nginx service to serve 443 port
docker compose --file docker-compose.prod.yml up -d --force-recreate nginx

echo "Server configuration is done"