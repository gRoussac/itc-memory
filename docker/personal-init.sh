#!/bin/sh

psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname postgres <<'SQL'
\getenv app_password PERSONAL_APP_PASSWORD
CREATE ROLE personal_memory LOGIN PASSWORD :'app_password';
CREATE DATABASE personal_memory OWNER personal_memory;
REVOKE CONNECT ON DATABASE personal_memory FROM PUBLIC;
SQL
