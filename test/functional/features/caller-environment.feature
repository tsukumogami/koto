Feature: The caller's koto settings stay out of the suite

  # The command prints variable names only, so a failure never shows a value.
  Scenario: A command gets neither KOTO_HOME nor a KOTO_SESSION_ variable
    Given a clean koto environment
    And the caller's shell sets koto variables
    When I run:
      """
      awk 'BEGIN { for (name in ENVIRON) print name }'
      """
    Then the exit code is 0
    And the output contains "KOTO_DECIDER"
    And the output does not contain "KOTO_HOME"
    And the output does not contain "KOTO_SESSION_"
    And the output does not contain "KOTO_SESSIONS_BASE"
