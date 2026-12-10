# ironflowx

The app built on Foundation: an engine you can serve, and a CLI that calls one.

## Language

**Event data**:
The payload of an event. It is JSON text unless the event has a content type.
_Avoid_: body, payload (alone)

**Content type**:
What an event's data is, when it is not JSON. If no content type is given, the data is JSON. `text/event-stream` is one.
_Avoid_: media type, MIME type, format

**JSON text**:
A string that holds a JSON value. The CLI prints it as that value, not as a quoted string.
_Avoid_: raw JSON, embedded JSON

**Executor test kit**:
`ironflowx kit`: the scenarios, built into the binary, that check by machine that an executor follows the protocol. "Conformance" is the name of foundation's CI job that runs this repository's suite, so the kit does not use it.
_Avoid_: conformance kit, conformance tests, compliance suite

**Kit subject**:
The executor a run of the executor test kit drives: each process the kit starts from the command it was given, under the kit subject contract.
_Avoid_: executor under test, target, SUT

**Scenario step**:
A Given, When or Then line of a behavior scenario. "Step" alone is a function's step, as foundation's glossary has it.
_Avoid_: step (alone, for this), test step

**Step script**:
The input of a run that the executor test kit starts: a JSON list of steps, which a kit subject performs in order.
_Avoid_: scenario script, test plan
