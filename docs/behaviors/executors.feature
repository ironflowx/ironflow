# The reference executors in release 0.4, each run as a child process against
# the binary. Conventions: README.md. The loop they implement:
# ../executors.md.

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

  @XTR-004 @release-0.4
  Scenario: A step that fails once is retried
    Given "pay" fails the first time
    When the function is started
    Then the run completes
    And the file holds "reserve" once and "pay" twice

  @XTR-005 @release-0.4
  Scenario: A step's last failure fails the run when the code does not handle it
    Given "pay" always fails and the function has 2 attempts
    When the function is started
    Then the run fails with the error of "pay"
    And the file holds "reserve" once, "pay" twice and no "notify"

  @XTR-006 @release-0.4
  Scenario: An executor outlives its lease by heartbeats
    Given "pay" takes 25 seconds and the executor claims 10 second leases
    When the function is started, and a second executor is waiting
    Then the run completes in execution 1

  @XTR-007 @release-0.4
  Scenario: A stopped executor gives its run back
    Given the function waits in "pay"
    When the executor is sent SIGTERM and another one starts
    Then the run completes, with no lost lease

  @XTR-008 @release-0.4
  Scenario: A frozen executor stops when it wakes
    Given the function waits in "pay" and the executor claims 10 second leases
    When the executor's process is frozen with SIGSTOP and another one completes the run
    And the first is continued
    Then it reports a conflict, performs no further step and claims again

  @XTR-009 @release-0.4
  Scenario: An output the engine refuses fails the run instead of repeating the work
    Given "pay" returns more than 512 KiB
    And the code does not handle the failure of "pay"
    When the function is started
    Then the run fails with an error that names the limit
    And the file holds "reserve" once and "pay" once

  @XTR-010 @release-0.4
  Scenario: A once step interrupted by a crash fails the run when the code does not handle it
    Given "pay" is a once step in which the function waits after writing its line
    When the executor is killed there with SIGKILL and another one starts
    Then the run fails with "ironflowx.unknown_outcome" and step 2 "pay"
    And the file holds "pay" once
