# The clean-machine trial's fixture: executors.feature's function with the work of "reserve" done
# outside its step, so a replay after the executor's kill does it again.
# shellcheck source=../../../crates/ironflowx-behaviors/tests/behaviors/executors/order.sh
. "$(dirname "${BASH_SOURCE[0]}")/../../../crates/ironflowx-behaviors/tests/behaviors/executors/order.sh"

main() {
  line reserve
  step reserve true || return
  step pay pay || return
  step notify notify || return
  jq -c '. + {done: true}' <<<"$1"
}
