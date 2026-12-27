---
name: compat-question
version: "1.0"
description: One question that names a level. The script also makes copies with the other level, with none, and without the block.
initial_state: review
variables:
  NOTE:
    description: What the question reads
    default: "compat note"
states:
  review:
    accepts:
      verdict:
        type: enum
        values: [proceed, stop]
        required: true
        description: Is the change ready?
        decider:
          stability: stable
          answers:
            proceed: {description: "The change is ready."}
            stop: {description: "The change isn't ready."}
          escape: {value: unclear, description: "Can't tell."}
          inputs:
            - {var: NOTE, label: note}
    transitions:
      - target: wrap
        when: {verdict: proceed}
      - target: rework
        when: {verdict: stop}
  rework:
    accepts:
      again: {type: boolean, required: true, description: Again?}
    transitions:
      - target: review
        when: {again: true}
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

## wrap

Wrap up.

## done

Done.
