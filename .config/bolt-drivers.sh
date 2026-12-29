#!/usr/bin/env bash
# The driver tier (rmp #514; tools/bolt-drivers/README.md): the official
# Neo4j drivers for Python, Go, Java, JavaScript and .NET, and a raw Bolt
# client, run one list of scenarios on a server; the results are compared with
# the record of Neo4j.
#
#     .config/bolt-drivers.sh [--drivers LIST] [--all-versions]
#         LPG_BOLT_SERVER=host:port         the server under test, with basic
#                                           authentication; its data is DELETED
#         LPG_BOLT_NOAUTH_SERVER=host:port  the same without authentication
#         LPG_BOLT_USER, LPG_BOLT_PASSWORD, LPG_BOLT_DATABASE
#         LPG_BOLT_DIALECT                  gql (default), cypher or memgraph
#       Without LPG_BOLT_SERVER, a Neo4j of the run itself is the server: this
#       checks that the record still holds.
#     .config/bolt-drivers.sh [--drivers LIST] record neo4j|memgraph
#         Runs everything twice on the reference server and writes its record.
#
# LIST has the suites to run, separated by commas: python, go, java,
# javascript, dotnet and raw (default: all). A record keeps the others.
# Generated scenarios take their values from LPG_TEST_SEED (printed first and
# last) and LPG_TEST_MULTIPLIER, and are compared with a Neo4j running in the
# same run. --all-versions repeats the driver scenarios with each Bolt version
# forced. The containers have at most 2 500 MiB, run one at a time, and are
# removed at the end with the temporary directory, also after a failure.
# Needs docker, jq, python3 with venv and pip, and for its suites go, java (22
# or later, with the module jdk.compiler), node (18) with npm, and dotnet (8).
# The drivers are fetched at the pinned versions, checked by hash, into the
# temporary directory; nothing is written to the user's home.
set -u
cd "$(dirname "$0")/.."
here=$PWD/tools/bolt-drivers
neo4j_image=${LPG_BOLT_NEO4J_IMAGE:-neo4j:2026.09.0}
memgraph_image=${LPG_BOLT_MEMGRAPH_IMAGE:-memgraph/memgraph:3.15.0}
if [[ -z ${LPG_TEST_SEED:-} ]]; then
    LPG_TEST_SEED=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
fi
export LPG_TEST_SEED LPG_TEST_MULTIPLIER=${LPG_TEST_MULTIPLIER:-1} PYTHONDONTWRITEBYTECODE=1
unset PYTHONPATH

all="python go java javascript dotnet raw"
chosen=$all
if [[ ${1:-} == --drivers ]]; then
    chosen=${2//,/ }
    shift 2
    for d in $chosen; do
        [[ " $all " == *" $d "* ]] || { echo "bolt-drivers: no suite $d; there are: $all"; exit 2; }
    done
    [[ -n $chosen ]] || { echo "bolt-drivers: --drivers needs a list"; exit 2; }
fi
drivers=${chosen/raw/}
has() { [[ " $chosen " == *" $1 "* ]]; }

mode=check reference=neo4j versions=()
case ${1:-} in
    '') ;;
    --all-versions) versions=(5.0 5.1 5.2 5.3 5.4 5.6 5.7 5.8 6.0) ;;
    record)
        mode=record reference=${2:-}
        # The versions below the highest, which the drivers choose themselves.
        case $reference in
            neo4j) versions=(5.0 5.1 5.2 5.3 5.4 5.6 5.7 5.8 6.0) ;;
            memgraph) ;;
            *) echo "bolt-drivers: record neo4j or record memgraph"; exit 2 ;;
        esac ;;
    *) echo "bolt-drivers: unknown argument $1"; exit 2 ;;
esac
if [[ -n ${LPG_BOLT_SERVER:-} && -z ${LPG_BOLT_NOAUTH_SERVER:-} ]]; then
    echo "bolt-drivers: LPG_BOLT_SERVER needs LPG_BOLT_NOAUTH_SERVER"
    exit 2
fi

name=lpg-bolt-drivers-$$
tmp=$(mktemp -d /tmp/lpg-bolt-drivers.XXXXXX) || exit 1
proxy=
cleanup() {
    [[ -n $proxy ]] && kill "$proxy" 2>/dev/null
    docker rm -fv "$name" >/dev/null 2>&1
    rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
echo "bolt-drivers: LPG_TEST_SEED=$LPG_TEST_SEED LPG_TEST_MULTIPLIER=$LPG_TEST_MULTIPLIER"
finish() {
    echo "bolt-drivers: exit $1, LPG_TEST_SEED=$LPG_TEST_SEED"
    exit "$1"
}
fail() {
    echo "bolt-drivers: $*"
    finish 1
}

# Processes of these suites get a bounded memory.
export NODE_OPTIONS=--max-old-space-size=1024 DOTNET_GCHeapHardLimit=0x40000000
export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 NUGET_PACKAGES=$tmp/nuget
# Nothing is left in the user's home: pip keeps no cache, and the caches of the
# other tools are in the temporary directory. curl fetches the jars, not Maven.
export PIP_NO_CACHE_DIR=1 npm_config_cache=$tmp/npm-cache
export NUGET_HTTP_CACHE_PATH=$tmp/nuget-http DOTNET_CLI_HOME=$tmp/dotnet-home
# -modcacherw: a module cache is read-only by default, and could not be deleted.
export GOCACHE=$tmp/go-build GOMODCACHE=$tmp/go-mod GOFLAGS=-modcacherw
agent="lpg (https://github.com/FlavioCFOliveira/lpg)"

# The drivers. The raw client needs the Python one. `venv` alone, because
# ensurepip may be missing.
python3 -m venv --without-pip "$tmp/venv" &&
    python3 -m pip --python "$tmp/venv/bin/python" install --quiet --disable-pip-version-check \
        --require-hashes --only-binary :all: -r "$here/python/requirements.txt" ||
    fail "the Python driver was not installed"
python=$tmp/venv/bin/python
meta=()
# used <driver> <version of the driver> <version of its platform>
used() {
    meta+=("$1_driver=$2" "$1=$3")
    echo "bolt-drivers: $1 driver $2 on $3"
}
if has python; then used python "$($python -c 'import neo4j; print(neo4j.__version__)')" "$($python -V)"; fi
if has go; then
    (cd "$here/go" && go build -mod=readonly -o "$tmp/go-suite" .) || fail "the Go suite was not built"
    used go "$(cd "$here/go" && go list -m -f '{{.Version}}' github.com/neo4j/neo4j-go-driver/v6)" "$(go env GOVERSION)"
fi
if has java; then
    mkdir "$tmp/jars"
    while read -r sum path; do
        jar=$tmp/jars/${path##*/}
        curl -fsSL -A "$agent" -o "$jar" "https://repo1.maven.org/maven2/$path" &&
            sha256sum --quiet -c <<<"$sum  $jar" || fail "$path was not fetched"
    done < <(grep -v '^#' "$here/java/jars.sha256")
    version=$(cd "$tmp/jars" && ls neo4j-java-driver-all-*.jar)
    version=${version#neo4j-java-driver-all-}
    used java "${version%.jar}" "$(java --version | head -n1)"
fi
if has javascript; then
    mkdir "$tmp/npm"
    cp "$here"/javascript/package*.json "$tmp/npm" &&
        npm ci --prefix "$tmp/npm" --cache "$tmp/npm-cache" --ignore-scripts --no-audit --no-fund \
            --loglevel=error --user-agent="$agent" >"$tmp/log" 2>&1 ||
        { cat "$tmp/log"; fail "the JavaScript driver was not installed"; }
    used javascript "$(jq -r '.packages["node_modules/neo4j-driver"].version' "$here/javascript/package-lock.json")" "$(node --version)"
fi
if has dotnet; then
    cp -r "$here/dotnet" "$tmp/dotnet" &&
        dotnet publish "$tmp/dotnet/Suite.csproj" -c Release -o "$tmp/dotnet-suite" --disable-build-servers \
            -p:RestoreLockedMode=true >"$tmp/log" 2>&1 || { cat "$tmp/log"; fail "the .NET suite was not built"; }
    used dotnet "$(jq -r '.dependencies["net8.0"]["Neo4j.Driver"].resolved' "$here/dotnet/packages.lock.json")" ".NET SDK $(dotnet --version)"
fi
$python "$here/generate.py" --seed "$LPG_TEST_SEED" --multiplier "$LPG_TEST_MULTIPLIER" \
    --out "$tmp/inputs.json" || fail "no inputs"

# start neo4j|memgraph auth|noauth: a reference server; its address in $server.
user=neo4j password=lpg-bolt-drivers
start() {
    docker rm -fv "$name" >/dev/null 2>&1
    local options=() image=$neo4j_image command=()
    if [[ $1 == neo4j ]]; then
        # A bookmark of the future waits 2 s here; the default is 30 s.
        options=(-e NEO4J_AUTH=none -e NEO4J_db_transaction_bookmark__ready__timeout=2s
            -e NEO4J_server_memory_heap_initial__size=1g -e NEO4J_server_memory_heap_max__size=1g
            -e NEO4J_server_memory_pagecache_size=256m)
        [[ $2 == auth ]] && options[1]=NEO4J_AUTH=$user/$password
    else
        # It goes on with a statement whose client has left: 15 s bound that.
        image=$memgraph_image command=(--telemetry-enabled=false --query-execution-timeout-sec=15)
        [[ $2 == auth ]] && options=(-e "MEMGRAPH_USER=$user" -e "MEMGRAPH_PASSWORD=$password")
    fi
    docker run -d --name "$name" --memory 2500m --memory-swap 2500m -p 127.0.0.1::7687 \
        "${options[@]}" "$image" "${command[@]}" >/dev/null || fail "$image did not start"
    server=$(docker port "$name" 7687/tcp | head -n1)
    digest=$(docker image inspect "$image" --format '{{join .RepoDigests " "}}')
    for _ in $(seq 90); do
        # Ready when it answers a handshake.
        $python - "$server" <<'PY' 2>/dev/null && return
import socket, sys
host, _, port = sys.argv[1].rpartition(":")
s = socket.create_connection((host, int(port)), timeout=2)
s.sendall(bytes.fromhex("6060B017 00000205") + bytes(12))
sys.exit(0 if s.recv(4) == bytes.fromhex("00000205") else 1)
PY
        sleep 1
    done
    fail "$image did not answer"
}

# run <suite> <phase> <address> <file>, on the server that dialect, user,
# password and database describe.
run() {
    local common=(address "$3" user "$user" password "$password" dialect "$dialect" database "$database" out "$4")
    [[ $1 != raw ]] && common+=(inputs "$tmp/inputs.json" phase "$2")
    local flags=() i
    for ((i = 0; i < ${#common[@]}; i += 2)); do flags+=("--${common[i]}" "${common[i + 1]}"); done
    case $1 in
        python) timeout 900 "$python" "$here/python/suite.py" "${flags[@]}" ;;
        go) timeout 900 "$tmp/go-suite" -home "$here" "${flags[@]}" ;;
        java) timeout 900 java -Xmx1g -cp "$tmp/jars/*" "$here/java/Suite.java" --home "$here" "${flags[@]}" ;;
        javascript) timeout 900 node "$here/javascript/suite.mjs" --modules "$tmp/npm" "${flags[@]}" ;;
        dotnet) timeout 900 dotnet "$tmp/dotnet-suite/Suite.dll" --home "$here" "${flags[@]}" ;;
        raw) timeout 900 "$python" "$here/raw/suite.py" "${flags[@]}" ;;
    esac || fail "the $1 suite did not finish (phase $2)"
}

# join <out> <file>…: one result file of several phases.
join() { jq -s 'add' "${@:2}" >"$1" || fail "no results"; }

# everything <dir> <address> <address without authentication>: all phases; an
# empty address starts the reference server.
everything() {
    mkdir -p "$1" "$tmp/part"
    local d at=$3
    if [[ -n ${drivers// /} ]]; then
        [[ -z $at ]] && { start "$reference" noauth; at=$server; }
        for d in $drivers; do run $d noauth "$at" "$tmp/part/$d.noauth"; done
    fi
    at=$2
    [[ -z $at ]] && { start "$reference" auth; at=$server; }
    for d in $drivers; do
        run $d auth "$at" "$tmp/part/$d.auth"
        run $d generated "$at" "$tmp/part/$d.generated"
        join "$1/$d.json" "$tmp/part/$d".{noauth,auth,generated}
    done
    if has raw; then run raw auth "$at" "$1/raw.json"; fi
    local v port
    for v in "${versions[@]}"; do
        echo "bolt-drivers: Bolt $v"
        $python "$here/raw/proxy.py" --to "$at" --version "$v" >"$tmp/port" &
        proxy=$!
        for _ in $(seq 50); do [[ -s $tmp/port ]] && break; sleep 0.1; done
        port=$(<"$tmp/port")
        for d in $drivers; do run $d auth "127.0.0.1:$port" "$1/$d@$v.json"; done
        kill "$proxy"
        wait "$proxy" 2>/dev/null
        proxy=
        : >"$tmp/port"
    done
}

as_reference() { user=neo4j password=lpg-bolt-drivers dialect=${1/neo4j/cypher} database=$1; }

if [[ $mode == record ]]; then
    as_reference "$reference"
    everything "$tmp/one" "" ""
    everything "$tmp/two" "" ""
    image=$neo4j_image more=()
    [[ $reference == memgraph ]] && image=$memgraph_image more=(--allow-broken)
    $python "$here/compare.py" record --runs "$tmp/one" "$tmp/two" --out "$here/records/$reference" "${more[@]}" \
        --meta "image=$image" "digest=$digest" "date=$(date -u +%F)" "${meta[@]}" || finish 1
    # driver-differences.json describes the drivers on Neo4j.
    [[ $reference == memgraph ]] && finish 0
    $python "$here/compare.py" drivers --results "$tmp/one" --record "$here/records/neo4j"
    finish $?
fi

rc=0
if [[ -z ${LPG_BOLT_SERVER:-} ]]; then
    as_reference neo4j
    everything "$tmp/results" "" ""
    $python "$here/compare.py" check --record "$here/records/neo4j" --results "$tmp/results" || rc=1
    $python "$here/compare.py" drivers --results "$tmp/results" --record "$here/records/neo4j" || rc=1
    finish $rc
fi
# The generated scenarios on Neo4j first, then everything on the server under test.
as_reference neo4j
mkdir -p "$tmp/reference"
[[ -n ${drivers// /} ]] && start neo4j auth
for d in $drivers; do run $d generated "$server" "$tmp/reference/$d.json"; done
docker rm -fv "$name" >/dev/null 2>&1
user=${LPG_BOLT_USER:-neo4j} password=${LPG_BOLT_PASSWORD:-lpg-bolt-drivers}
dialect=${LPG_BOLT_DIALECT:-gql} database=${LPG_BOLT_DATABASE:-/public/lpg}
# Another Neo4j or a Memgraph has no allowed differences.
allowed=(--database "$database")
[[ -f $here/allowed-$dialect.json ]] && allowed+=(--allowed "$here/allowed-$dialect.json")
everything "$tmp/results" "$LPG_BOLT_SERVER" "$LPG_BOLT_NOAUTH_SERVER"
echo "bolt-drivers: fixed scenarios against the record of Neo4j"
$python "$here/compare.py" check --record "$here/records/neo4j" --results "$tmp/results" "${allowed[@]}" || rc=1
[[ -z ${drivers// /} ]] && finish $rc
echo "bolt-drivers: generated scenarios against the Neo4j of this run"
$python "$here/compare.py" same --results "$tmp/reference" "$tmp/results" "${allowed[@]}" || rc=1
finish $rc
