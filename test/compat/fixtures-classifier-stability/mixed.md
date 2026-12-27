---
name: compat-mixed
version: "1.0"
description: An unnamed question beside an experimental one, and an unnamed criterion beside a stable and an experimental one. The texts of the three uses with a level hold the marker zq-levelled.
initial_state: scope
variables:
  NOTE:
    description: What the questions read
    default: "compat note"
states:
  scope:
    accepts:
      urgency:
        type: enum
        values: [high, low]
        required: true
        description: How urgent is the change?
        decider:
          answers:
            high: {description: "It can't wait.", mode: auto}
            low: {description: "It can wait.", mode: auto}
          escape: {value: unclear, description: "Can't tell."}
          inputs:
            - {var: NOTE, label: note}
      size:
        type: enum
        values: [small, large]
        required: false
        description: How big is the change? zq-levelled
        decider:
          stability: experimental
          answers:
            small: {description: "One file."}
            large: {description: "Several parts."}
          escape: {value: unclear, description: "Can't tell."}
          inputs:
            - {var: NOTE, label: note}
    transitions:
      - target: work
        when: {urgency: high}
      - target: later
        when: {urgency: low}
  later:
    accepts:
      again: {type: boolean, required: true, description: Again?}
    transitions:
      - target: scope
        when: {again: true}
  work:
    gates:
      comments:
        type: decider-check
        command: "cat slice.txt"
        label: comments
        criteria:
          links:
            rule_ref: "https://example.org/rules/links"
            question: "Does every comment with a link say what it leads to?"
            pass: "Each link is explained."
            fail: "A link stands alone."
            escape: "No link, or it can't be judged."
            mode: veto
          reasons:
            rule_ref: "https://example.org/rules/reasons"
            question: "Does every comment give a reason? zq-levelled"
            pass: "Each comment says why."
            fail: "A comment restates the code."
            escape: "Can't tell."
            stability: stable
          tone:
            rule_ref: "https://example.org/rules/tone"
            question: "Is every comment friendly? zq-levelled"
            pass: "Each comment is friendly."
            fail: "A comment isn't friendly."
            escape: "Can't tell."
            stability: experimental
    transitions:
      - target: wrap
  wrap:
    accepts:
      closed: {type: boolean, required: true, description: Closed?}
    transitions:
      - target: done
        when: {closed: true}
  done:
    terminal: true
---

## scope

Size the change.

## later

Leave it for now.

## work

Do the work.

## wrap

Wrap up.

## done

Done.
