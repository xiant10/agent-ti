# The targets every t10 sub project has (the workspace's proposals/dev-loop.md).
# CI runs make ci.
# make test needs nothing running: the Postgres store's tests skip. make test-db
# needs make db-up, and runs them too.

TEST_DATABASE_URL ?= postgres://postgres:test@localhost:55432/test?sslmode=disable

.PHONY: build lint test ci test-db db-up db-down

build:
	cargo build --locked

lint:
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

test-db:
	TEST_DATABASE_URL='$(TEST_DATABASE_URL)' cargo test --locked

# The throwaway Postgres every t10 repo's tests share: started here, or reused
# when another repo started it.
db-up:
	@docker start t10-test-pg >/dev/null 2>&1 || docker run -d --name t10-test-pg -e POSTGRES_PASSWORD=test -e POSTGRES_DB=test -p 55432:5432 postgres:17-alpine >/dev/null
	@until docker exec t10-test-pg pg_isready -h 127.0.0.1 -U postgres -q; do sleep 1; done

db-down:
	@docker rm -f t10-test-pg >/dev/null 2>&1 || true

ci: lint test-db
