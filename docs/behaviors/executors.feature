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
