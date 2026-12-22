#!/usr/bin/env bash
# Runs the workbench under load for a while and samples what should stay flat.
#
#   perf/soak.sh <minutes> <samples.csv>
#
# It serves the workbench and works its queue on the database of DATABASE_URL, which `migrate` and,
# for a large store, `load` prepared, and whose read model is caught up. Until the minutes are
# over it races 200 students for a course's 10 seats, then subscribes 50 students durably to
# another, again and again. Every 30 seconds it writes a line of the samples: the memory of the
# server and of the worker, the connections to the database, the commands waiting in the inbox,
# and how far the read model is behind. At the end it stops the load and samples until the inbox
# is empty and the read model has caught up, or two minutes pass.
#
# It needs a release build (`cargo build --release --example workbench`), `curl`, and the
# PostgreSQL of compose.yaml, whose `psql` it uses.
set -euo pipefail

minutes=$1 samples=$2
cd "$(dirname "$0")/.."
bin=$PWD/target/release/examples/workbench
: "${DATABASE_URL:?set DATABASE_URL to the database to soak}"
database=${DATABASE_URL##*/}
port=${SOAK_PORT:-8767}
url=http://127.0.0.1:$port

sql() {
    docker compose exec -T postgres psql -U postgres -d "$database" -Atc "$1"
}

"$bin" serve --port "$port" >/dev/null 2>&1 &
server=$!
"$bin" queue:work >/dev/null 2>&1 &
worker=$!
trap 'kill $server $worker 2>/dev/null || true' EXIT
for _ in $(seq 100); do
    curl -fsS "$url/up" >/dev/null 2>&1 && break
    sleep 0.1
done

sample() {
    local lag
    lag=$(sql "SELECT (SELECT next_position FROM lamport_head) - coalesce((SELECT position FROM lamport_checkpoints WHERE processor = 'CourseRoster'), 0)")
    echo "$(date +%s),$(ps -o rss= -p $server | tr -d ' '),$(ps -o rss= -p $worker | tr -d ' '),$(sql "SELECT count(*) FROM pg_stat_activity WHERE datname = '$database' AND pid <> pg_backend_pid()"),$(sql "SELECT count(*) FROM lamport_commands WHERE status = 'pending'"),$lag" >>"$samples"
}

echo "time,server_rss_kb,worker_rss_kb,connections,inbox_pending,roster_lag" >"$samples"
sample

end=$(($(date +%s) + minutes * 60))
(
    round=0
    while (($(date +%s) < end)); do
        "$bin" race --url "$url" --students 200 --seats 10 >/dev/null 2>&1 || echo "a race went wrong in round $round" >&2
        course=soak-$(date +%s)-$round
        curl -fsS -o /dev/null -H 'Content-Type: application/json' -d "{\"course\":\"$course\",\"capacity\":50}" "$url/api/courses"
        seq 50 | xargs -P 10 -I{} curl -fsS -o /dev/null -X POST \
            -H "Authorization: Bearer token-soak-{}" -H "Idempotency-Key: $course-{}" \
            "$url/api/courses/$course/subscriptions"
        round=$((round + 1))
    done
    echo "$round" >"$samples.rounds"
) &
load=$!

while kill -0 $load 2>/dev/null; do
    sleep 30
    sample
done
wait $load

# The load is over: the inbox empties and the read model catches up.
for _ in $(seq 24); do
    sleep 5
    sample
    [[ $(tail -1 "$samples" | cut -d, -f5,6) == "0,0" ]] && break
done
echo "rounds: $(cat "$samples.rounds"), last sample: $(tail -1 "$samples")"
rm -f "$samples.rounds"
