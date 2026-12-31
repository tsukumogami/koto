---
name: compat-levelled
version: "1.0"
description: A stable question, an experimental question, and a check with a stable and an experimental criterion. The texts of all four hold the marker zq-levelled.
initial_state: review
variables:
  NOTE:
    description: What the questions read
    default: "compat note"
states:
  review:
    accepts:
      verdict:
        type: enum
        values: [proceed, stop]
        required: true
        description: Is the change ready? zq-levelled
        decider:
          stability: stable
          answers:
            proceed: {description: "The change is ready."}
            stop: {description: "The change isn't ready."}
          escape: {value: unclear, description: "Can't tell."}
          inputs:
            - {var: NOTE, label: note}
    transitions:
      - target: scope
        when: {verdict: proceed}
      - target: rework
        when: {verdict: stop}
  rework:
    accepts:
      again: {type: boolean, required: true, description: Again?}
    transitions:
      - target: review
        when: {again: true}
  scope:
    accepts:
      size:
        type: enum
        values: [small, large]
        required: true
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
        when: {size: small}
      - target: rework
        when: {size: large}
  work:
    gates:
      comments:
        type: decider-check
        command: "cat slice.txt"
        label: comments
        criteria:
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

## review

Review the change.

## rework

Rework the change.

## scope

Size the change.

## work

Do the work.

## wrap

Wrap up.

## done

Done.
