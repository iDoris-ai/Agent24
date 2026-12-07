# Assert the real CLI contract and credential boundary before simulating setup.
test "$1" = setup && test "$2" = omlx
out=''
managed=0
bind_count=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --out-dir) shift; out="$1" ;;
        --managed) managed=1 ;;
        # oMLX is only ever managed by iDoris: no discovery, no adopted endpoint, no key.
        --auto|--endpoint|--api-key-stdin|--managed-port|--load-mode) exit 96 ;;
        --bind) shift; test "$1" = daily=real-model; bind_count=$((bind_count+1)) ;;
    esac
    shift
done
# The shell adds PWD, SHLVL and _; setup inherits HOME and PATH for discovery.
if /usr/bin/env | /usr/bin/grep -vE '^(PATH=|HOME=|IDORIS_ALLOCATED_BUDGET_BYTES=0|PWD=|SHLVL=|_=)' | /usr/bin/grep -q .; then exit 93; fi
if /usr/bin/env | /usr/bin/grep -q 'IDORIS_OMLX_API_KEY\|PROXY'; then exit 91; fi
test "$IDORIS_ALLOCATED_BUDGET_BYTES" = 0
test "$managed" = 1 && test "$bind_count" = 1
# The managed engine's key belongs to iDoris: nothing may arrive on stdin.
if IFS= read -r key; then exit 95; fi
