# The reference executors, today's and release 0.5's, each run as a child
# process against the binary: what the executor test kit does not check of
# them. That is an event's run, the executor's process killed alone, the
# engine's own crash, the failure a step's code reports, a stop and a refused
# output. The kit checks the rest (../executors.md, "The executor test kit"),
# so XTR-004, XTR-006, XTR-008 and XTR-010 are retired. Release 0.5's run the
# scenarios of the releases it knew. Conventions: README.md. The loop they
# implement: ../executors.md.

@XTR
Feature: An executor in any language

  Background:
    Given the engine is served on a fresh data directory
    And a function that performs steps "reserve", "pay" and "notify", each writing a line to a file
    And a reference executor with a key that holds only "execute"

  @XTR-001 @release-0.4
  Scenario: An event runs a function to its end
    When a client emits the event that triggers it
    Then the run completes with the function's output
    And the file holds "reserve", "pay" and "notify", once each

  @XTR-002 @release-0.4
  Scenario: A killed executor repeats no recorded step
    Given the function waits in "pay" after writing its line
    When the executor's process is killed there with SIGKILL and another one starts
    Then the run completes
    And the file holds "reserve" and "notify" once, and "pay" twice

  @XTR-003 @release-0.4
  Scenario: A killed engine repeats no recorded step
    Given the function waits in "pay" after writing its line
    When the engine is killed there with SIGKILL and served again, and the function is let go
    Then the run completes
    And the file holds "reserve", "pay" and "notify", once each

  @XTR-005 @release-0.4
  Scenario: A step's last failure fails the run when the code does not handle it
    Given "pay" always fails and the function has 2 attempts
    When the function is started
    Then the run fails with the error of "pay"
    And the file holds "reserve" once, "pay" twice and no "notify"

  @XTR-007 @release-0.4
  Scenario: A stopped executor gives its run back
    Given the function waits in "pay"
    When the executor is sent SIGTERM and another one starts
    Then the run completes, with no lost lease

  @XTR-009 @release-0.4
  Scenario: An output the engine refuses fails the run instead of repeating the work
    Given "pay" returns more than 512 KiB
    And the code does not handle the failure of "pay"
    When the function is started
    Then the run fails with an error that names the limit
    And the file holds "reserve" once and "pay" once

  @XTR-014 @release-0.6
  Scenario: A sleep holds no lease, and the executor finishes the run after it
    Given function "remind" whose code performs step "load", sleeps 10 seconds in step "nap", then performs step "send", appending each step it performs to a file
    And a reference executor of "remind@v1" runs
    When a run of "remind" is started
    Then within 8 seconds the run reads queued with no lease, and the file shows "load"
    And within 20 seconds the run completes, and the file shows "load" once and "send" once

  @XTR-015 @release-0.6
  Scenario: The executor ends a hung step at its timeout, and the run fails once attempts run out
    Given function "hang" with step_timeout_seconds 2 and max_attempts 2, whose step "work" starts a child that sleeps 60 seconds
    And a reference executor of "hang@v1" with a 10 second lease runs
    When a run of "hang" is started
    Then within 20 seconds the run reads failed with "ironflowx.step_timed_out" after 2 attempts
    And no child of the executor is left

  @XTR-016 @release-0.6
  Scenario: The executor stops at once when a heartbeat says its execution is over
    Given function "long" whose step "work" starts a child that sleeps 60 seconds
    And a reference executor of "long@v1" with a 10 second lease waits in step "work" of a run
    When the operator relabels the run to "v2"
    Then within 15 seconds the child has ended and the executor logs a conflict
