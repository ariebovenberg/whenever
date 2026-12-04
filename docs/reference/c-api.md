---
myst:
  html_meta:
    description: >-
      The whenever C API for extension modules: the C_API_v1 capsule, its
      records and functions, the threading, lifetime, and versioning contract,
      and the include/whenever.h header.
---

(c-api)=
# C API

The C API lets an **extension module** read and build `whenever` values
without a Python call per value. An extension module is compiled code that
Python imports, in C, Rust, or another language: a dataframe library that
converts a column of `ZonedDateTime`s, or a Rust crate that converts to
[jiff](https://docs.rs/jiff) types.

If you write Python, you don't need this page. The methods of each type are
your API, and {ref}`to_bytes() <binary-format>` covers a compact,
language-neutral payload.

If you maintain such an extension, read on. The API is a table of function
pointers, published as the capsule `whenever.C_API_v1`. Through it, each
of the seven core types converts to and from a plain C record. Only the
**Rust extension** publishes the table. The **pure-Python backend** has no
such attribute, so a consumer falls back to `to_bytes()` and
`from_bytes()`, which both backends provide and which carry the same
fields.

Rust consumers use the [`pyo3-whenever`](https://github.com/ariebovenberg/pyo3-whenever)
crate, which wraps the table and the fallback behind one API and converts
to and from jiff types.

## Importing the table

```c
#include "whenever.h"

/* Keep `capsule` for as long as you use `api`. */
static int
import_whenever(PyObject **capsule, const Whenever_CAPI **api)
{
    PyObject *module = PyImport_ImportModule("whenever");
    if (module == NULL) {
        return -1;
    }
    /* AttributeError: the pure-Python backend is installed */
    *capsule = PyObject_GetAttrString(module, "C_API_v1");
    Py_DECREF(module);
    if (*capsule == NULL) {
        return -1;
    }
    *api = PyCapsule_GetPointer(*capsule, WHENEVER_CAPSULE_NAME);
    if (*api == NULL) {
        Py_CLEAR(*capsule);
        return -1;
    }
    if (strcmp((*api)->magic, WHENEVER_CAPSULE_NAME) != 0
        || (*api)->struct_size < (int32_t)sizeof(Whenever_CAPI)) {
        PyErr_SetString(PyExc_ImportError,
                        "whenever.C_API_v1 is not the table whenever.h describes");
        Py_CLEAR(*capsule);
        return -1;
    }
    return 0;
}
```

A module that imports per interpreter gets that interpreter's table, with
that interpreter's type objects. If your module supports subinterpreters,
keep the capsule in its module state, not in a static. Every
function takes the table as its first argument; pass the pointer the
capsule handed out, never a copy of the struct.

Keep the capsule object for as long as you use the table. The capsule holds
a reference to the module that owns the table and the type objects, so the
table cannot be freed while you hold the capsule. `PyCapsule_Import`
returns only the pointer, which is why the example reads the attribute
instead. `pyo3-whenever` keeps the capsule the same way.

## Records

Each record holds the fields of the {ref}`binary format <binary-format>` by
value, in host byte order: `Whenever_Date`, `Whenever_Time`,
`Whenever_PlainDateTime`, `Whenever_Instant`, `Whenever_OffsetDateTime`,
`Whenever_ZonedDateTime`, and `Whenever_TimeDelta`. The header lists each
field's range.

A `Whenever_ZonedDateTime` carries its time zone ID as a byte range the
record never owns: a pointer and a `Py_ssize_t` length, not NUL-terminated.
The length is as wide as the lengths in CPython's own API, so passing
`strlen()` of a long string cannot truncate it into the name of another
time zone. Extracted,
the pointer leads into the object and stays valid while the caller holds a
reference to it. Passed to a constructor, it is the caller's memory, read
during the call only; `whenever` keeps its own copy of the ID, so a `&str`
borrowed from a jiff time zone, a Rust `String`, or a C literal all serve.
A system time zone without a time zone ID extracts with a null pointer and
cannot be constructed.

`SYSTEM_TZ` has no counterpart in the API. It names a time zone at call
time, in Python; the `ZonedDateTime` it produces carries the resolved time
zone and extracts like any other.

## Functions

**Extractors** such as `date_extract` fill a record from an object. They
return `0` when the object is exactly the type, and `1` otherwise, writing
nothing and setting no exception, so trying each type in turn costs no
more than the type checks. Other values are reserved for an object of the
right type whose value the record cannot hold. No extractor returns one
yet. Treat any value other than `0` and `1` as a failure to extract, and
raise your own exception: an extractor never sets one, because that would
need the thread state it does not require. The table's type slots (`DateType` and the others)
serve a consumer that dispatches on `Py_TYPE(obj)` first; the types have no
subclasses.

**Constructors** such as `date_new` build an object from a record, returning
a new reference, or NULL with `ValueError` set for a field out of range.
A `ZonedDateTime` has two: `zoned_datetime_from_instant`, which places an
instant in a named time zone using `whenever`'s own time zone data, and
`zoned_datetime_new`, which takes a record as written. `zoned_datetime_new`
resolves the stored offset against the time zone rules the way
`ZonedDateTime.parse_iso()` does, with the `offset_mismatch` and
`disambiguation` policies passed as the integers the header's enums define.
Both are required; there is no implicit default. Both constructors raise
`ValueError` for a field out of range or a `tz_id` that is null or not
UTF-8, and `TimeZoneNotFoundError` for an ID the time zone data does not
have; the header lists each function's exceptions.

## Threads

Constructors require an attached thread state (the GIL, on default builds),
like any C API call that creates objects.

Extractors do not. They make no CPython call: the type check reads the
object's type pointer, and the payload is immutable for the object's
lifetime. A consumer may run them on any thread, with the GIL released,
for example to convert a column of values in parallel.
It must hold a strong reference to the object during the call, and for as
long as it reads the time zone ID the record points into.

This holds for all of v1. It rests on two properties that `whenever` keeps
for that reason: the types have no subclasses, so the type check is one
pointer comparison, and an object's payload is complete when the object is
created and never changes after.

## Versioning

The records never change, and within v1 the table only grows at the end.
A record cannot grow, because the consumer allocates it: a larger record
would overrun the memory that a consumer built against an older header
allocated. A record that needs more fields arrives as a new type, with new
functions appended to the table.
`struct_size` says how far the providing build's table goes, and
`version_minor` is bumped when fields are appended; check both before using
a field this header did not list when the consumer was built. A breaking
change would ship as a second capsule next to this one, under a new name,
with v1 kept for a deprecation window. See {ref}`stability`.

## The header

The header ships in the sdist and the repository, not in the wheel: copy
it, or declare the structs in the consumer's own language, as
`pyo3-whenever` does.

```{literalinclude} ../../include/whenever.h
:language: c
```
