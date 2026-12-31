---
name: compat-check
version: "1.0"
description: One criterion that names a level. The script also makes copies with the other level and with none.
initial_state: work
states:
  work:
    gates:
      comments:
        type: decider-check
        command: "cat slice.txt"
        label: comments
        criteria:
          reasons:
            rule_ref: "https://example.org/rules/reasons"
            question: "Does every comment give a reason?"
            pass: "Each comment says why."
            fail: "A comment restates the code."
            escape: "Can't tell."
            stability: stable
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Do the work.

## done

Done.
