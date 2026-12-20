# List recipes
default:
    @just --list

# Start backend (bacon) and frontend (vite) in one terminal
dev:
    mprocs

# Everything CI would run
check: check-rust check-web check-site

check-rust:
    # stable, like CI and the Docker build: nightly clippy accepts code that stable rejects
    cargo +stable clippy --workspace --all-targets -- -D warnings
    cargo run -q --bin openapi -- --check
    cargo test --workspace

check-web:
    pnpm --dir web check
    pnpm --dir web lint
    pnpm --dir web gen:api --check

# Type-checks the site, then builds the docs, which fails on a broken internal link, and the marketing pages
check-site:
    pnpm --dir site check
    pnpm --dir site build
    pnpm --dir site build:marketing

# Serve the documentation site locally, reloading as pages change
docs:
    pnpm --dir site dev

# Serve the marketing pages (the app's host in production) at http://localhost:4322
marketing:
    pnpm --dir site dev:marketing

# Regenerate openapi.json and the TypeScript API types
gen-api:
    cargo run -q --bin openapi
    pnpm --dir web gen:api

fmt:
    cargo fmt --all
    pnpm --dir web format

# Regenerate each time zone's city and coordinates, for the sun's times, from this machine's tzdata
zone-cities:
    #!/usr/bin/env sh
    set -eu
    zi=/usr/share/zoneinfo
    out=server/src/scheduler/recurrence/zone-cities.tsv
    {
        echo "# From tzdata $(sed -n 's/^# version //p' "$zi/tzdata.zi"): zone.tab, plus the links to its zones. Regenerate with just zone-cities."
        awk -F'\t' '
            function degrees(text, width,   sign, value) {
                sign = substr(text, 1, 1) == "-" ? -1 : 1
                value = substr(text, 2, width) + substr(text, width + 2, 2) / 60
                if (length(text) > width + 3) value += substr(text, width + 4, 2) / 3600
                return sign * value
            }
            FNR == NR {
                if ($0 ~ /^#/) next
                match($2, /^[+-][0-9]+/)
                city = $3; sub(/.*\//, "", city); gsub(/_/, " ", city)
                row[$3] = sprintf("%.4f\t%.4f\t%s", degrees(substr($2, 1, RLENGTH), 2), degrees(substr($2, RLENGTH + 1), 3), city)
                next
            }
            $1 == "L" && !($3 in row) && ($2 in row) { row[$3] = row[$2] }
            END { for (zone in row) print zone "\t" row[zone] }
        ' "$zi/zone.tab" FS=' ' "$zi/tzdata.zi" | LC_ALL=C sort
    } > "$out"
    echo "wrote $(grep -vc '^#' "$out") zones to $out"

# Build frontend and backend for production
build: build-web build-server

# Bundle the SPA into web/dist
build-web:
    pnpm --dir web build

# Release binary; SQLX_OFFLINE uses the committed .sqlx cache instead of a live database
build-server:
    SQLX_OFFLINE=true cargo build --release -p server

# Apply pending migrations to DATABASE_URL
migrate:
    sqlx migrate run --source server/migrations

# Run the release binary; serves web/dist and the API on one port (needs `just build` first)
start:
    ./target/release/server

# Build, migrate, then start
prod: build migrate start

# Build the production image locally
docker-build:
    docker build -t whatomato .

# Preview the changelog entries since the last release
changelog:
    git cliff --unreleased --strip all

# Bump the version, regenerate CHANGELOG.md, commit, tag vX.Y.Z and push; pre-releases (-alpha.N, -beta.N, -rc.N) from any branch, stable only from main
release version:
    #!/usr/bin/env sh
    set -eu
    echo "{{version}}" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-(alpha|beta|rc)\.[0-9]+)?$' || { echo "version must look like 1.2.3 or 1.2.3-alpha.1 (alpha, beta, rc)"; exit 1; }
    case "{{version}}" in
        *-*) ;;
        *) [ "$(git branch --show-current)" = main ] || { echo "stable releases are cut from main"; exit 1; } ;;
    esac
    git diff --quiet && git diff --cached --quiet || { echo "commit or stash your changes first"; exit 1; }
    sed -i '/^\[workspace\.package\]/,/^\[/ s/^version = ".*"/version = "{{version}}"/' Cargo.toml
    cargo update --workspace --offline
    just gen-api
    git cliff --tag "v{{version}}" -o CHANGELOG.md
    # the template leaves blank lines at the end
    printf '%s\n' "$(cat CHANGELOG.md)" > CHANGELOG.md
    git add Cargo.toml Cargo.lock openapi.json web/src/api/schema.d.ts CHANGELOG.md
    git commit -m "chore: release v{{version}}"
    git tag -a "v{{version}}" -m "v{{version}}"
    git push origin HEAD "v{{version}}"
