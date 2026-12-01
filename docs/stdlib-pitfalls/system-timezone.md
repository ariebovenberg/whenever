---
hide-toc: true
myst:
  html_meta:
    description: >-
      Why the standard library's implicit conversion to the system time zone makes
      code depend on machine configuration, and represents the result as a fixed
      offset.
---

(stdlib-system-tz)=
# The system time zone is used implicitly

In the standard library,
converting to the system time zone is implicit--and often the default.
While this may be convenient in some cases,
it's hardly something you want to depend on in most applications.
In most cases, it's a surprise to developers when their code
suddenly depends on the system configuration.

For example, you may be surprised to learn that the output of these lines
depend on the system time zone:

```python
>>> datetime.fromtimestamp(t)  # returns a naive datetime in the system time zone
>>> my_datetime.astimezone(None)  # converts to the system time zone if none is given
>>> date.today()  # returns a date in the system time zone
```

This implicit behavior makes it hard to see when code is depending on the system configuration.
Many applications do not need the system time zone at all—but can stumble into it accidentally.

Worse, the system time zone obtained this way is represented as a **fixed offset** or **naive**,
not a full set of rules.
That means the resulting datetime is not safe for arithmetic across DST transitions.

## How `whenever` solves this

`whenever` makes converting to the system time zone an explicit operation,
and never assumes this intention implicitly.

This is the case when giving a `PlainDateTime` a time zone:

```python
>>> from whenever import PlainDateTime
>>> dt = PlainDateTime(2024, 3, 9, 15, 0, 0)
>>> dt.assume_tz(SYSTEM_TZ)
ZonedDateTime("2024-03-09 15:00:00-05:00[America/New_York]")
```

or when converting from a moment in time:

```python
>>> now = Instant.now()
>>> now.to_tz(SYSTEM_TZ)
ZonedDateTime("2024-03-09 10:30:00-05:00[America/New_York]")
```

The resulting time zone always has the full knowledge of DST rules and historical changes,
making it safe for further operations.
