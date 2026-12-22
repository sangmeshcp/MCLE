#!/bin/sh
# Runs a background MCLE for CI jobs. Shared by the connectors in action/ and integrations/.
#
#   mcle-ci.sh start          install if needed, start, wait, write <state dir>/env.sh
#   mcle-ci.sh report [dir]   write report.{md,json,xml}; exit 10 on MCLE_CI_STRICT violations
#   mcle-ci.sh stop           stop the instance started by `start`
#
# Settings (environment):
#   MCLE_CI_VERSION    release tag, or `latest` (default)
#   MCLE_CI_DIR        state directory (default ./.mcle-ci); one per instance
#   MCLE_CI_PORT       HTTP port (default 0: a free port, wire protocols too)
#   MCLE_CI_ARGS       extra `mcle start` flags, split on whitespace
#   MCLE_CI_TIMEOUT    seconds to wait for readiness (default 30)
#   MCLE_CI_STRICT     L1 or L2
#   MCLE_CI_BIN        use this binary instead of installing one
#   MCLE_CI_CACHE      directory for installed binaries (default <state dir>/bin)
#   MCLE_CI_INSTALLER  path or URL of install.sh
#   MCLE_CI_REF        git ref to fetch install.sh from when there is no local copy (default main)
set -eu

die() {
    echo "mcle-ci: $*" >&2
    exit 1
}

state=${MCLE_CI_DIR:-$PWD/.mcle-ci}
export NO_PROXY="localhost,127.0.0.1${NO_PROXY:+,$NO_PROXY}"
export no_proxy="$NO_PROXY"

install_mcle() {
    if [ -n "${MCLE_CI_BIN:-}" ]; then
        echo "$MCLE_CI_BIN"
        return
    fi
    version=${MCLE_CI_VERSION:-latest}
    case "$version" in
        *[!A-Za-z0-9.-]*) die "bad version '$version'" ;;
    esac
    dir=${MCLE_CI_CACHE:-$state/bin}/$version
    # A pinned release never changes, so an existing binary is reused; `latest` is not.
    if [ "$version" = latest ] || [ ! -x "$dir/mcle" ]; then
        installer=${MCLE_CI_INSTALLER:-}
        if [ -z "$installer" ]; then
            here=$(cd "$(dirname "$0")" && pwd)
            if [ -f "$here/../install.sh" ]; then
                installer=$here/../install.sh
            else
                installer=https://raw.githubusercontent.com/sangmeshcp/MCLE/${MCLE_CI_REF:-main}/install.sh
            fi
        fi
        case "$installer" in
            https://* | file://*)
                curl -fsSL --retry 3 -o "$state/install.sh" "$installer" || die "cannot fetch $installer"
                installer=$state/install.sh
                ;;
        esac
        sh "$installer" --version "$version" --dir "$dir" >&2 || die "install failed"
    fi
    echo "$dir/mcle"
}

# The port file is one line of JSON.
field() {
    sed -n "s/.*\"$1\":\"\{0,1\}\([^\",}]*\).*/\1/p" "$state/ports.json"
}

quote() {
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

write_env() {
    url=$1
    bin=$2
    no_tls=
    case " ${MCLE_CI_ARGS:-} " in *" --no-tls "*) no_tls=--no-tls ;; esac
    # shellcheck disable=SC2086
    "$bin" env --url "$url" $no_tls >"$state/env.raw"
    # `mcle env` cannot know the wire ports of a running instance; they are in the port file.
    host=${url#*://}
    host=${host%:*}
    {
        sed -n 's/^export //p' "$state/env.raw"
        p=$(field kafka)
        [ -z "$p" ] || [ "$p" = null ] || echo "MCLE_KAFKA_BOOTSTRAP=$host:$p"
        p=$(field amqp)
        if [ -n "$p" ] && [ "$p" != null ]; then
            cs="Endpoint=sb://$host:$p;SharedAccessKeyName=RootManageSharedAccessKey;SharedAccessKey=mcle;UseDevelopmentEmulator=true"
            echo "MCLE_AMQP_ENDPOINT=amqp://$host:$p"
            echo "MCLE_EVENTHUB_CONNECTION_STRING=$cs"
            echo "MCLE_SERVICEBUS_CONNECTION_STRING=$cs"
        fi
        p=$(field registry)
        [ -z "$p" ] || [ "$p" = null ] || echo "MCLE_REGISTRY=$host:$p"
        p=$(field dns)
        [ -z "$p" ] || [ "$p" = null ] || echo "MCLE_DNS=$host:$p"
    } >"$state/env"
    : >"$state/env.sh"
    while IFS= read -r line; do
        echo "export ${line%%=*}=$(quote "${line#*=}")" >>"$state/env.sh"
    done <"$state/env"
    rm -f "$state/env.raw"
}

start() {
    mkdir -p "$state"
    state=$(cd "$state" && pwd)
    [ ! -f "$state/pid" ] || ! kill -0 "$(cat "$state/pid")" 2>/dev/null ||
        die "already running from $state (mcle-ci.sh stop first)"
    bin=$(install_mcle)
    rm -f "$state/ports.json" "$state/env" "$state/env.sh"
    set -f
    # shellcheck disable=SC2086
    nohup "$bin" start --port "${MCLE_CI_PORT:-0}" --port-file "$state/ports.json" \
        ${MCLE_CI_ARGS:-} >"$state/mcle.log" 2>&1 </dev/null &
    pid=$!
    set +f
    echo "$pid" >"$state/pid"
    echo "$bin" >"$state/binary"

    timeout=${MCLE_CI_TIMEOUT:-30}
    tries=$((timeout * 10))
    url=
    while [ -z "$url" ]; do
        if ! kill -0 "$pid" 2>/dev/null; then
            cat "$state/mcle.log" >&2
            die "mcle exited during startup"
        fi
        if [ -f "$state/ports.json" ] && grep -q '}' "$state/ports.json"; then
            url=$(field url)
        else
            tries=$((tries - 1))
            if [ "$tries" -le 0 ]; then
                cat "$state/mcle.log" >&2
                kill "$pid" 2>/dev/null || true
                die "no port file after ${timeout}s"
            fi
            sleep 0.1
        fi
    done
    "$bin" wait --url "$url" --timeout "$timeout"
    write_env "$url" "$bin"
    echo "mcle-ci: ready at $url (pid $pid)"
}

report() {
    [ -f "$state/env" ] || die "nothing running from $state"
    out=${1:-$state/report}
    mkdir -p "$out"
    bin=$(cat "$state/binary")
    url=$(sed -n 's/^MCLE_ENDPOINT=//p' "$state/env")
    strict=${MCLE_CI_STRICT:-}
    case "$strict" in
        "" | L1 | L2) ;;
        *) die "MCLE_CI_STRICT must be L1 or L2" ;;
    esac
    for pair in md:report.md json:report.json junit:report.xml; do
        # shellcheck disable=SC2086
        "$bin" report --url "$url" --format "${pair%%:*}" ${strict:+--strict "$strict"} >"$out/${pair#*:}"
    done
    echo "mcle-ci: report written to $out"
    # `mcle report` exits 0 even with violations; the JSON report lists them.
    if [ -n "$strict" ] && ! grep -q '"violations":\[\]' "$out/report.json"; then
        sed -n '/Strict-mode violations/,$p' "$out/report.md" >&2
        exit 10
    fi
}

stop() {
    [ -f "$state/pid" ] || return 0
    pid=$(cat "$state/pid")
    # The PID may have been reused since `start`.
    case "$(ps -p "$pid" -o comm= 2>/dev/null || true)" in
        *mcle*)
            kill "$pid" 2>/dev/null || true
            i=0
            while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 50 ]; do
                i=$((i + 1))
                sleep 0.1
            done
            ;;
    esac
    rm -f "$state/pid"
}

case "${1:-}" in
    start) start ;;
    report) report "${2:-}" ;;
    stop) stop ;;
    *) die "usage: mcle-ci.sh start|report [dir]|stop" ;;
esac
