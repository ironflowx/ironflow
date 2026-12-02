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
