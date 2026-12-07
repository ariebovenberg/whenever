use core::ffi::{CStr, c_int, c_void};
use core::ptr::null_mut as NULL;
use pyo3_ffi::*;

pub(crate) use crate::domain::offset_datetime::OffsetDateTime;
use crate::domain::time_delta::{ParseError, div_nanos};

use crate::classes::plain_datetime::DateTimeBoundaryUnit;
use crate::{
    classes::{date::Date, plain_datetime, time::Time, time_delta::TimeDelta},
    common::{
        compat::{
            FORMAT_KEYWORD_WARNING, parse_pattern_keyword, warn_deprecated,
            warn_lossy_stdlib_subclass,
        },
        disambiguation::Disambiguation,
        fmt,
        format_args::{self, Suffix},
        instant::{TimestampUnit, extract_instant, parse_instant_arg},
        pattern, pickle, rfc2822, round_args as round,
        shift_args::{parse_datetime_shift_arg, parse_datetime_shift_kwargs},
    },
    docstrings as doc,
    domain::{difference::DifferenceSpec, scalar::*, units::*},
    py::*,
    pymodule::State,
};

impl OffsetDateTime {
    pub(crate) fn to_stdlib_datetime(self, api: &PyDateTime_CAPI) -> PyResult<Owned<PyDateTime>> {
        let tz = api.new_timezone(self.offset)?;
        api.new_datetime(self.to_plain(), Some(*tz))
    }

    pub(crate) fn from_stdlib_datetime(dt: PyDateTime) -> PyResult<Self> {
        let date = Date::from_stdlib_date(dt.date());
        let time = Time::from_stdlib_datetime(dt);
        date.at(time)
            .assume_offset(Offset::from_stdlib_datetime(dt)?)
            .ok_or_range_err()
    }
}

impl Offset {
    /// Get the offset from a Python datetime
    pub(crate) fn from_stdlib_datetime(dt: PyDateTime) -> PyResult<Self> {
        let offset = dt.utcoffset()?;
        if offset.is_none() {
            raise_value_err("datetime is naive; use PlainDateTime() instead")?
        }
        // SAFETY: the stdlib's utcoffset() returns None or a timedelta
        // (possibly a subclass)
        let py_delta = unsafe { (*offset).cast_unchecked::<PyTimeDelta>() };
        if py_delta.microseconds_component() != 0 {
            raise_value_err("offset must be a whole number of seconds")?
        }
        // SAFETY: the stdlib checks the offset is strictly within 24 hours
        Ok(Offset::new_unchecked(
            py_delta.days_component() * S_PER_DAY + py_delta.seconds_component(),
        ))
    }

    /// Read an offset. A caller that succeeds then calls
    /// [`Offset::warn_if_int`], so a call that raises emits no warning.
    pub(crate) fn from_py(obj: PyObj, state: &State) -> PyResult<Self> {
        if let Some(py_int) = obj.cast_allow_subclass::<PyInt>() {
            Offset::from_hours(py_int.to_i64()?)
                .ok_or_value_err("offset must be between -24 and 24 hours")
        } else if let Some(TimeDelta { secs, subsec }) = obj.extract(*state.time_delta_type) {
            if subsec.get() == 0 {
                Offset::from_i64(secs.get())
                    .ok_or_value_err("offset must be between -24 and 24 hours")
            } else {
                raise_value_err("offset must be a whole number of seconds")?
            }
        } else {
            raise_type_err("offset must be a TimeDelta")?
        }
    }

    pub(crate) fn warn_if_int(obj: PyObj, state: &State) -> PyResult<()> {
        if obj.cast_allow_subclass::<PyInt>().is_some() {
            warn_deprecated(state, doc::INTEGER_OFFSET_DEPRECATION_MSG, 1)?;
        }
        Ok(())
    }
}

impl PyPayload for OffsetDateTime {
    fn class(state: &State) -> PyClass<Self> {
        *state.offset_datetime_type
    }
}

fn __new__(cls: PyClass<OffsetDateTime>, args: PyTuple, kwargs: Option<PyDict>) -> PyReturn {
    if args.len() == 1 {
        let arg = args.iter().next().unwrap();
        let nkwargs = kwargs.map_or(0, |d| d.len());
        let is_str = PyStr::isinstance(arg);
        let dt = (!is_str)
            .then(|| arg.cast_allow_subclass::<PyDateTime>())
            .flatten();
        if (is_str || dt.is_some())
            && let Some((key, _)) = kwargs.and_then(|d| d.iteritems().next())
        {
            return raise_unexpected_kwarg("OffsetDateTime", key);
        }
        if is_str {
            return parse_iso(cls, arg);
        }
        if let Some(dt) = dt {
            let odt = OffsetDateTime::from_stdlib_datetime(dt)?;
            warn_lossy_stdlib_subclass::<PyDateTime>(cls.state(), arg, "datetime")?;
            return odt.to_obj(cls);
        }
        if nkwargs == 0 {
            return raise_type_err(
                "OffsetDateTime() requires an ISO 8601 string or datetime.datetime",
            );
        }
    }
    let mut year: i64 = 0;
    let mut month: i64 = 0;
    let mut day: i64 = 0;
    let mut hour: i64 = 0;
    let mut minute: i64 = 0;
    let mut second: i64 = 0;
    let mut nanosecond: i64 = 0;
    let mut offset: *mut PyObject = NULL();

    let fmt = if IS_LP64 {
        c"lll|lll$lO:OffsetDateTime"
    } else {
        c"LLL|LLL$LO:OffsetDateTime"
    };
    parse_args_kwargs!(
        args, kwargs, fmt, year, month, day, hour, minute, second, nanosecond, offset
    );

    let offset_obj = offset
        .borrow_opt()
        .ok_or_type_err("OffsetDateTime() missing 1 required keyword-only argument: 'offset'")?;
    let offset = Offset::from_py(offset_obj, cls.state())?;
    let result = Date::from_i64_components(year, month, day)
        .ok_or_value_err("invalid date")?
        .at(Time::from_i64_components(hour, minute, second, nanosecond)
            .ok_or_value_err("invalid time")?)
        .assume_offset(offset)
        .ok_or_range_err()?;
    Offset::warn_if_int(offset_obj, cls.state())?;
    result.to_obj(cls)
}

fn __repr__(_: PyType, OffsetDateTime { date, time, offset }: OffsetDateTime) -> PyReturn {
    PyAsciiStrBuilder::format((
        b"OffsetDateTime(\"",
        date.iso_format(false),
        b' ',
        time.iso_format(fmt::Precision::Auto, false),
        offset.iso_format(false),
        b"\")",
    ))
}

fn __str__(_: PyType, OffsetDateTime { date, time, offset }: OffsetDateTime) -> PyReturn {
    PyAsciiStrBuilder::format((
        date.iso_format(false),
        b'T',
        time.iso_format(fmt::Precision::Auto, false),
        offset.iso_format(false),
    ))
}

fn __richcmp__(
    cls: PyClass<OffsetDateTime>,
    a: OffsetDateTime,
    b_obj: PyObj,
    op: c_int,
) -> PyReturn {
    let inst_a = a.to_instant();
    let Some(inst_b) = extract_instant(b_obj, cls.state()) else {
        return not_implemented();
    };
    CompareOp::from_ffi(op).apply(inst_a, inst_b).to_py()
}

pub(crate) extern "C" fn __hash__(slf: PyObj) -> Py_hash_t {
    hashmask(
        // SAFETY: self type is always passed to __hash__
        unsafe { slf.assume_heaptype::<OffsetDateTime>() }
            .1
            .to_instant()
            .python_hash(),
    )
}

fn __add__(obj_a: PyObj, obj_b: PyObj) -> PyReturn {
    binary_operation::<OffsetDateTime>(obj_a, obj_b, "+", |operands| {
        let BinaryCall::ExtTypes { cls, slf, other } = operands else {
            return Ok(None);
        };
        let state = cls.state();
        let Some(tdelta) = other.extract(*state.time_delta_type) else {
            return Ok(None);
        };
        let result = slf.shift(tdelta).ok_or_range_err()?;
        if !tdelta.is_zero() {
            offset_stale_warning(state, doc::OFFSET_SHIFT_STALE_MSG)?;
        }
        Ok(Some(result.to_obj(cls)?))
    })
}

fn __sub__(obj_a: PyObj, obj_b: PyObj) -> PyReturn {
    binary_operation::<OffsetDateTime>(obj_a, obj_b, "-", |operands| {
        let (cls, slf, other) = match operands {
            BinaryCall::SameType { cls, slf, other } => {
                return Ok(Some(
                    slf.to_instant()
                        .diff(other.to_instant())
                        .to_obj(*cls.state().time_delta_type)?,
                ));
            }
            BinaryCall::ExtTypes { cls, slf, other } => (cls, slf, other),
            BinaryCall::OtherTypes => return Ok(None),
        };
        let state = cls.state();
        if let Some(tdelta) = other.extract(*state.time_delta_type) {
            let result = slf.shift(-tdelta).ok_or_range_err()?;
            if !tdelta.is_zero() {
                offset_stale_warning(state, doc::OFFSET_SHIFT_STALE_MSG)?;
            }
            return Ok(Some(result.to_obj(slf.class())?));
        }
        let Some(inst_b) = extract_instant(other, state) else {
            return Ok(None);
        };
        Ok(Some(
            slf.to_instant()
                .diff(inst_b)
                .to_obj(*state.time_delta_type)?,
        ))
    })
}

static SLOTS: PyDefSlice<PyType_Slot> = PyDefSlice::new(&[
    slotmethod!(OffsetDateTime, Py_tp_new, __new__),
    slotmethod!(OffsetDateTime, Py_tp_str, __str__, 1),
    slotmethod!(OffsetDateTime, Py_tp_repr, __repr__, 1),
    slotmethod!(OffsetDateTime, Py_tp_richcompare, __richcmp__),
    slotmethod!(Py_nb_add, __add__, 2),
    slotmethod!(Py_nb_subtract, __sub__, 2),
    PyType_Slot {
        slot: Py_tp_doc,
        pfunc: doc::OFFSETDATETIME.as_ptr() as *mut c_void,
    },
    PyType_Slot {
        slot: Py_tp_hash,
        pfunc: __hash__ as *mut c_void,
    },
    PyType_Slot {
        slot: Py_tp_methods,
        pfunc: METHODS.as_pfunc(),
    },
    PyType_Slot {
        slot: Py_tp_getset,
        pfunc: GETSETTERS.as_pfunc(),
    },
    PyType_Slot {
        slot: Py_tp_dealloc,
        pfunc: generic_dealloc::<OffsetDateTime> as *mut c_void,
    },
    PyType_Slot {
        slot: 0,
        pfunc: NULL(),
    },
]);

fn strict_eq(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, obj_b: PyObj) -> PyReturn {
    if let Some(odt) = obj_b.extract(cls) {
        (slf == odt).to_py()
    } else {
        raise_type_err("strict_eq() argument must be an OffsetDateTime")?
    }
}

fn exact_eq(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, obj_b: PyObj) -> PyReturn {
    let result = strict_eq(cls, slf, obj_b)?;
    warn_deprecated(
        cls.state(),
        c"exact_eq() is deprecated; use strict_eq() instead",
        1,
    )?;
    Ok(result)
}

pub(crate) fn to_instant(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.to_instant().to_obj(*cls.state().instant_type)
}

fn to_fixed_offset(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, args: &[PyObj]) -> PyReturn {
    match handle_opt_arg("to_fixed_offset", args)? {
        None => slf.to_obj(cls),
        Some(offset_obj) => {
            let result = slf
                .to_instant()
                .to_offset(Offset::from_py(offset_obj, cls.state())?)
                .ok_or_range_err()?;
            Offset::warn_if_int(offset_obj, cls.state())?;
            result.to_obj(cls)
        }
    }
}

fn to_tz(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, tz_obj: PyObj) -> PyReturn {
    let state = cls.state();
    slf.to_instant()
        .into_zoned_obj(state.load_tz(tz_obj)?, *state.zoned_datetime_type)
}

fn to_system_tz(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    let state = cls.state();
    warn_deprecated(
        state,
        c"to_system_tz() is deprecated; use to_tz(SYSTEM_TZ) instead",
        1,
    )?;
    slf.to_instant()
        .into_zoned_obj(state.tz_store.get_system_tz()?, *state.zoned_datetime_type)
}

fn assume_tz(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let tz_obj = handle_one_arg("assume_tz", args)?;

    // Parse offset_mismatch kwarg
    let mut mismatch_obj: Option<PyObj> = None;
    let mut dis_obj: Option<PyObj> = None;
    handle_kwargs("assume_tz", kwargs, |key, value, eq| {
        if eq(key, *state.strs.offset_mismatch) {
            mismatch_obj = Some(value);
        } else if eq(key, *state.strs.disambiguation) {
            dis_obj = Some(value);
        } else {
            return Ok(false);
        }
        Ok(true)
    })?;

    let mismatch = match mismatch_obj {
        None => OffsetMismatch::Raise,
        Some(v) => OffsetMismatch::from_py(v, state)?,
    };
    let dis = dis_obj
        .map(|value| Disambiguation::from_py(value, state))
        .transpose()?;

    let tz = state.load_tz(tz_obj)?;

    // Compute what offset the time zone has at this instant
    let instant = slf.to_instant();
    let actual_offset = tz.offset_for_instant(instant.epoch);

    if matches!(mismatch, OffsetMismatch::KeepInstant) || actual_offset == slf.offset {
        // Offsets match (or we're keeping the instant): create ZDT from instant
        return instant.into_zoned_obj(tz, *state.zoned_datetime_type);
    }

    match mismatch {
        OffsetMismatch::Raise => raise(
            *state.exc_invalid_offset,
            format!(
                "offset {} does not match {}",
                slf.offset,
                crate::classes::zoned_datetime::tz_err_display(&tz.key)
            ),
        ),
        OffsetMismatch::KeepLocal => slf
            .to_plain()
            .resolve_with_disambiguation(&tz, dis, state)?
            .into_zoned_obj_unchecked(tz, *state.zoned_datetime_type),
        OffsetMismatch::KeepInstant => unreachable!(),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum OffsetMismatch {
    Raise,
    KeepInstant,
    KeepLocal,
}

impl OffsetMismatch {
    pub(crate) fn from_py(obj: PyObj, state: &State) -> PyResult<Self> {
        match_interned_str(
            "offset_mismatch",
            obj,
            &[
                (*state.strs.raise, Self::Raise),
                (*state.strs.keep_instant, Self::KeepInstant),
                (*state.strs.keep_local, Self::KeepLocal),
            ],
        )
    }
}

pub(crate) fn unpickle(state: &State, arg: PyObj) -> PyReturn {
    pickle::decode_offset(arg.expect_bytes()?)
        .ok_or_value_err(pickle::INVALID_DATA)?
        .to_obj(*state.offset_datetime_type)
}

fn to_stdlib(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.to_stdlib_datetime(cls.state().py_api()?)
        .map(Owned::into_obj)
}

fn date(cls: PyClass<OffsetDateTime>, OffsetDateTime { date, .. }: OffsetDateTime) -> PyReturn {
    date.to_obj(*cls.state().date_type)
}

fn time(cls: PyClass<OffsetDateTime>, OffsetDateTime { time, .. }: OffsetDateTime) -> PyReturn {
    time.to_obj(*cls.state().time_type)
}

fn day_of_week(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    let members = cls.state().weekday_enum_members.get()?;
    Ok(members[(slf.date.day_of_week() as u8 - 1) as usize].newref())
}

fn day_of_year(_: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.date.day_of_year().to_py()
}

fn days_in_month(_: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.date.days_in_month().to_py()
}

fn days_in_year(_: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.date.days_in_year().to_py()
}

fn in_leap_year(_: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.date.is_in_leap_year().to_py()
}

fn start_of(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let stale_offset_ok = handle_one_kwarg("start_of", *state.strs.stale_offset_ok, kwargs)?;
    let unit = DateTimeBoundaryUnit::from_py(handle_one_arg("start_of", args)?, state)?;
    let result = slf
        .to_plain()
        .start_of_unit(unit)
        .ok_or_range_err()?
        .assume_offset(slf.offset)
        .ok_or_range_err()?;
    if !match stale_offset_ok {
        Some(value) => value.is_truthy()?,
        None => false,
    } {
        offset_stale_warning(state, doc::OFFSET_START_END_OF_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn end_of(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let stale_offset_ok = handle_one_kwarg("end_of", *state.strs.stale_offset_ok, kwargs)?;
    let unit = DateTimeBoundaryUnit::from_py(handle_one_arg("end_of", args)?, state)?;
    let result = slf
        .to_plain()
        .end_of_unit(unit)
        .ok_or_range_err()?
        .assume_offset(slf.offset)
        .ok_or_range_err()?;
    if !match stale_offset_ok {
        Some(value) => value.is_truthy()?,
        None => false,
    } {
        offset_stale_warning(state, doc::OFFSET_START_END_OF_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn offset_stale_warning(state: &State, msg: &CStr) -> PyResult<()> {
    warn_with_class(*state.warn_potentially_stale_offset, msg, 1)
}

/// Read the `stale_offset_ok` flag, rejecting any other keyword.
fn parse_stale_offset_ok(fname: &str, kwargs: &mut IterKwargs, state: &State) -> PyResult<bool> {
    let mut suppress = false;
    handle_kwargs(fname, kwargs, |key, value, eq| {
        if eq(key, *state.strs.stale_offset_ok) {
            suppress = value.is_truthy()?;
        } else {
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(suppress)
}

fn replace_date(
    cls: PyClass<OffsetDateTime>,
    OffsetDateTime { time, offset, .. }: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let date = handle_one_arg("replace_date", args)?
        .extract(*state.date_type)
        .ok_or_type_err("replace_date() argument must be a Date")?;
    let stale_ok = parse_stale_offset_ok("replace_date", kwargs, state)?;
    // Validate before warning: a call that raises must not warn
    let result = date.at(time).assume_offset(offset).ok_or_range_err()?;
    if !stale_ok {
        offset_stale_warning(state, doc::OFFSET_REPLACE_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn replace_time(
    cls: PyClass<OffsetDateTime>,
    OffsetDateTime { date, offset, .. }: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let time = handle_one_arg("replace_time", args)?
        .extract(*state.time_type)
        .ok_or_type_err("replace_time() argument must be a Time")?;
    let stale_ok = parse_stale_offset_ok("replace_time", kwargs, state)?;
    // Validate before warning: a call that raises must not warn
    let result = date.at(time).assume_offset(offset).ok_or_range_err()?;
    if !stale_ok {
        offset_stale_warning(state, doc::OFFSET_REPLACE_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn format_iso(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    format_args::format_datetime_iso(
        slf.date,
        slf.time,
        cls.state(),
        args,
        kwargs,
        Suffix::Offset(slf.offset),
    )
}

fn parse_iso(cls: PyClass<OffsetDateTime>, arg: PyObj) -> PyReturn {
    OffsetDateTime::parse_iso(
        arg.cast_allow_subclass::<PyStr>()
            // NOTE: this exception message also needs to make sense when
            // called through the constructor
            .ok_or_type_err("parse_iso() argument must be a string")?
            .as_utf8()?,
    )
    .or_else(|e| match e {
        ParseError::Invalid => raise_value_err(format!("invalid ISO 8601 string: {arg}")),
        ParseError::OutOfRange => raise_range_err(),
    })?
    .to_obj(cls)
}

fn replace(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    handle_no_args("replace", args)?;
    let state = cls.state();
    let mut components = slf.to_plain().components();
    let mut offset = slf.offset;
    let mut suppress_stale = false;
    // A stated offset is not carried, so it never goes stale
    let mut offset_obj = None;

    handle_kwargs("replace", kwargs, |k, v, eq| {
        if eq(k, *state.strs.stale_offset_ok) {
            suppress_stale = v.is_truthy()?;
        } else if eq(k, *state.strs.offset) {
            offset = Offset::from_py(v, state)?;
            offset_obj = Some(v);
        } else {
            return components.set_from_kwarg(k, v, state, eq);
        }
        Ok(true)
    })?;

    // Validate before warning: a call that raises must not warn
    let result = components
        .into_plain()?
        .assume_offset(offset)
        .ok_or_range_err()?;

    match offset_obj {
        Some(obj) => Offset::warn_if_int(obj, state)?,
        None if !suppress_stale => offset_stale_warning(state, doc::OFFSET_REPLACE_STALE_MSG)?,
        None => {}
    }

    result.to_obj(cls)
}

fn now(cls: PyClass<OffsetDateTime>, args: &[PyObj], kwargs: &mut IterKwargs) -> PyReturn {
    let state = cls.state();
    let offset_obj = handle_one_arg("now", args)?;
    let stale_ok = parse_stale_offset_ok("now", kwargs, state)?;
    let offset = Offset::from_py(offset_obj, state)?;
    let result = state.now()?.to_offset(offset).ok_or_range_err()?;
    Offset::warn_if_int(offset_obj, state)?;
    if !stale_ok {
        offset_stale_warning(state, doc::OFFSET_NOW_STALE_MSG)?;
    }
    result.to_obj(cls)
}

pub(crate) fn to_plain(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.to_plain().to_obj(*cls.state().plain_datetime_type)
}

pub(crate) fn timestamp(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    handle_no_args("timestamp", args)?;
    let unit = handle_one_kwarg("timestamp", *cls.state().strs.unit, kwargs)?
        .map(|value| TimestampUnit::from_py(value, cls.state()))
        .transpose()?
        .unwrap_or(TimestampUnit::Second);
    unit.timestamp(slf.to_instant()).to_py()
}

pub(crate) fn timestamp_millis(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    warn_deprecated(
        cls.state(),
        c"timestamp_millis() is deprecated; use timestamp(unit='millisecond') instead",
        1,
    )?;
    slf.to_instant().timestamp_millis().to_py()
}

pub(crate) fn timestamp_nanos(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    warn_deprecated(
        cls.state(),
        c"timestamp_nanos() is deprecated; use timestamp(unit='nanosecond') instead",
        1,
    )?;
    slf.to_instant().timestamp_nanos().to_py()
}

fn add(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    shift_method(cls, slf, args, kwargs, false)
}

fn subtract(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    shift_method(cls, slf, args, kwargs, true)
}

#[inline(never)]
fn shift_method(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
    negate: bool,
) -> PyReturn {
    let fname = if negate { "subtract" } else { "add" };
    let state = cls.state();
    let mut suppress_stale = false;

    let shift = match handle_opt_arg(fname, args)? {
        Some(arg) => {
            for (key, value) in kwargs.by_ref() {
                if unicode_eq(key, *state.strs.stale_offset_ok) {
                    suppress_stale = value.is_truthy()?;
                } else {
                    raise_mixed_args(fname)?;
                }
            }
            parse_datetime_shift_arg(fname, arg, state)?
        }
        None => parse_datetime_shift_kwargs(fname, kwargs, state, |k, v, eq| {
            if eq(k, *state.strs.stale_offset_ok) {
                suppress_stale = v.is_truthy()?;
                Ok(true)
            } else {
                Ok(false)
            }
        })?,
    };

    let result = slf.shift_by(shift.negate_if(negate)).ok_or_range_err()?;
    if !suppress_stale && !shift.is_zero() {
        offset_stale_warning(state, doc::OFFSET_SHIFT_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn difference(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, arg: PyObj) -> PyReturn {
    let state = cls.state();
    let other_inst = parse_instant_arg("difference", arg, state)?;

    slf.to_instant()
        .diff(other_inst)
        .to_obj(*state.time_delta_type)
}

fn __reduce__(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    let data = pickle::encode_offset(slf);
    [
        cls.state().unpickle_offset_datetime.newref(),
        [data.to_py()?].into_pytuple()?,
    ]
    .into_pytuple()
}

/// The deprecated `from_timestamp*` shims: (ts, /, *, offset, stale_offset_ok).
/// Validate and compute first, so a call that raises emits no warning.
fn from_timestamp_deprecated(
    cls: PyClass<OffsetDateTime>,
    fname: &str,
    unit: TimestampUnit,
    deprecation: &CStr,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let mut suppress_stale = false;
    let mut offset = None;
    handle_kwargs(fname, kwargs, |key, value, eq| {
        if eq(key, *state.strs.stale_offset_ok) {
            suppress_stale = value.is_truthy()?;
        } else if eq(key, *state.strs.offset) {
            offset = Some((Offset::from_py(value, state)?, value));
        } else {
            return Ok(false);
        }
        Ok(true)
    })?;
    if args.len() != 1 {
        raise_type_err(format!(
            "{}() takes 1 positional argument but {} were given",
            fname,
            args.len()
        ))?
    }
    let (offset, offset_obj) = offset.ok_or_else_type_err(|| {
        format!("{fname}() missing 1 required keyword-only argument: 'offset'")
    })?;
    let result = unit.parse(args[0])?.to_offset(offset).ok_or_range_err()?;

    Offset::warn_if_int(offset_obj, state)?;
    warn_deprecated(state, deprecation, 1)?;
    if !suppress_stale {
        offset_stale_warning(state, doc::OFFSET_FROM_TIMESTAMP_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn from_timestamp(
    cls: PyClass<OffsetDateTime>,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    from_timestamp_deprecated(
        cls,
        "from_timestamp",
        TimestampUnit::Second,
        c"OffsetDateTime.from_timestamp() is deprecated; use Instant.from_timestamp(...).to_fixed_offset(...) instead",
        args,
        kwargs,
    )
}

fn from_timestamp_millis(
    cls: PyClass<OffsetDateTime>,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    from_timestamp_deprecated(
        cls,
        "from_timestamp_millis",
        TimestampUnit::Millisecond,
        c"OffsetDateTime.from_timestamp_millis() is deprecated; use Instant.from_timestamp(..., unit='millisecond').to_fixed_offset(...) instead",
        args,
        kwargs,
    )
}

fn from_timestamp_nanos(
    cls: PyClass<OffsetDateTime>,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    from_timestamp_deprecated(
        cls,
        "from_timestamp_nanos",
        TimestampUnit::Nanosecond,
        c"OffsetDateTime.from_timestamp_nanos() is deprecated; use Instant.from_timestamp(..., unit='nanosecond').to_fixed_offset(...) instead",
        args,
        kwargs,
    )
}

fn format_rfc2822(_: PyType, slf: OffsetDateTime) -> PyReturn {
    let fmt = rfc2822::format(slf);
    // SAFETY: we know the format is ASCII only
    unsafe { std::str::from_utf8_unchecked(&fmt[..]) }.to_py()
}

fn parse_rfc2822(cls: PyClass<OffsetDateTime>, arg: PyObj) -> PyReturn {
    let s = arg
        .cast_allow_subclass::<PyStr>()
        .ok_or_type_err("parse_rfc2822() argument must be a string")?;
    let (date, time, offset) = rfc2822::parse(s.as_utf8()?)
        .ok_or_else_value_err(|| format!("invalid RFC 2822 string: {arg}"))?;
    date.at(time)
        .assume_offset(offset)
        .ok_or_range_err()?
        .to_obj(cls)
}

fn round(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    let state = cls.state();
    let round::Args {
        increment,
        mode,
        suppress_stale,
    } = round::Args::parse(args, kwargs, state, round::ArgsContext::Offset, true)?;
    let round_nanos = match increment {
        round::RoundIncrement::Day => NS_PER_DAY,
        round::RoundIncrement::Exact(ns) => ns.get(),
    };
    let OffsetDateTime {
        mut date,
        time,
        offset,
    } = slf;
    let (time_rounded, next_day) = time.round(round_nanos, mode);
    if next_day == 1 {
        date = date.tomorrow().ok_or_range_err()?;
    }
    let result = OffsetDateTime::new(date, time_rounded, offset).ok_or_range_err()?;
    if !suppress_stale {
        offset_stale_warning(state, doc::OFFSET_ROUND_STALE_MSG)?;
    }
    result.to_obj(cls)
}

fn since(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    offset_since(cls, slf, args, kwargs, false)
}

fn until(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
) -> PyReturn {
    offset_since(cls, slf, args, kwargs, true)
}

#[inline(never)]
fn offset_since(
    cls: PyClass<OffsetDateTime>,
    slf: OffsetDateTime,
    args: &[PyObj],
    kwargs: &mut IterKwargs,
    flip: bool,
) -> PyReturn {
    let fname = if flip { "until" } else { "since" };
    let state = cls.state();

    let other = handle_one_arg(fname, args)?
        .extract(cls)
        .ok_or_else_type_err(|| format!("{fname}() argument must be an OffsetDateTime"))?;

    let same_offset = slf.offset == other.offset;
    let mut suppress_stale = false;
    let spec = DifferenceSpec::parse_with(fname, kwargs, state, |k, v, eq| {
        if eq(k, *state.strs.stale_offset_ok) {
            suppress_stale = v.is_truthy()?;
            Ok(true)
        } else {
            Ok(false)
        }
    })?;
    let offset_mismatch = || {
        raise_value_err(format!(
            "calendar units require the same offset, got {} and {}",
            slf.offset, other.offset
        ))
    };

    match spec {
        DifferenceSpec::Total(unit) => {
            let (a, b) = if flip { (other, slf) } else { (slf, other) };
            // Single unit: return float
            match unit.to_exact() {
                Ok(u) => {
                    // Exact unit: absolute time difference.
                    // For nanoseconds (in_nanos == 1), return int to preserve full precision.
                    let nanos = a.to_instant().diff(b.to_instant()).total_nanos();
                    let unit_nanos = u.in_nanos();
                    if unit_nanos == 1 {
                        nanos.to_py()
                    } else {
                        div_nanos(nanos, unit_nanos.into()).to_py()
                    }
                }
                Err(_) => {
                    // Calendar unit: requires same offset, delegate to plain float.
                    // The fraction after the whole units is a remainder under
                    // the fixed offset.
                    if !same_offset {
                        return offset_mismatch();
                    }
                    if !suppress_stale {
                        offset_stale_warning(state, doc::OFFSET_DIFFERENCE_STALE_MSG)?;
                    }
                    plain_datetime::plain_since_inner(
                        state,
                        a.to_plain(),
                        b.to_plain(),
                        DifferenceSpec::Total(unit),
                        false, // flip already applied above
                    )
                }
            }
        }
        DifferenceSpec::InUnits {
            units,
            mode,
            increment,
        } => {
            match (units.has_calendar(), same_offset) {
                // same offset: use the plain datetime rounding logic (days are always 24h)
                (true, true) => {
                    // Rounding reads the remainder after the calendar units, too
                    if (units.has_exact() || mode != round::Mode::Trunc) && !suppress_stale {
                        offset_stale_warning(state, doc::OFFSET_DIFFERENCE_STALE_MSG)?;
                    }
                    plain_datetime::plain_since_inner(
                        state,
                        slf.to_plain(),
                        other.to_plain(),
                        DifferenceSpec::InUnits {
                            units,
                            mode,
                            increment,
                        },
                        flip,
                    )
                }
                (true, false) => offset_mismatch(),
                _ => {
                    // Different offsets, exact units only: compute via TimeDelta
                    let (a, b) = if flip { (other, slf) } else { (slf, other) };
                    let diff = a.to_instant().diff(b.to_instant());
                    let result = diff
                        .in_exact_units(
                            // SAFETY: we've already checked there are only exact units
                            units.to_exact_assuming_24h_days().unwrap(),
                            increment,
                            mode,
                        )
                        .ok_or_range_err()?;
                    result.to_obj(state)
                }
            }
        }
    }
}

fn format(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, pattern_obj: PyObj) -> PyReturn {
    let pattern_pystr = pattern_obj
        .cast_allow_subclass::<PyStr>()
        .ok_or_type_err("format() argument must be a string")?;
    let pattern_str = pattern_pystr.as_utf8()?;
    let pattern = pattern::CompiledPattern::compile(pattern_str).into_value_err()?;
    pattern.validate(pattern::CategorySet::DATE_TIME_OFFSET, "OffsetDateTime")?;
    let result = pattern.format(&slf.to_plain().pattern_values().with_offset(slf.offset))?;
    pattern.warn(*cls.state().warn_whenever, *cls.state().warn_deprecation)?;
    Ok(result)
}

fn __format__(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime, spec_obj: PyObj) -> PyReturn {
    if spec_obj.is_truthy()? {
        format(cls, slf, spec_obj)
    } else {
        __str__(cls.into(), slf)
    }
}

fn parse(cls: PyClass<OffsetDateTime>, args: &[PyObj], kwargs: &mut IterKwargs) -> PyReturn {
    let s_obj = handle_one_arg("parse", args)?;
    let s_pystr = s_obj
        .cast_allow_subclass::<PyStr>()
        .ok_or_type_err("parse() argument must be a string")?;
    let s = s_pystr.as_utf8()?;

    let (fmt_obj, renamed) = parse_pattern_keyword(kwargs, cls.state())?;
    let fmt_pystr = fmt_obj
        .cast_allow_subclass::<PyStr>()
        .ok_or_type_err("pattern must be a string")?;
    let fmt_bytes = fmt_pystr.as_utf8()?;

    let pattern = pattern::CompiledPattern::compile(fmt_bytes).into_value_err()?;
    pattern.validate(pattern::CategorySet::DATE_TIME_OFFSET, "OffsetDateTime")?;
    let parsed = pattern.parse(s).into_value_err()?;
    let offset = parsed
        .offset_secs
        .ok_or_value_err("pattern must include an offset specifier (x/X)")?;
    let date = parsed.date()?;
    parsed.validate_weekday(date)?;
    let time = parsed.time()?;
    // offset is already validated (scalar::Offset) — no range check needed here.
    let result = date
        .at(time)
        .assume_offset(offset)
        .ok_or_range_err()?
        .to_obj(cls)?;
    pattern.warn(*cls.state().warn_whenever, *cls.state().warn_deprecation)?;
    if renamed {
        warn_deprecated(cls.state(), FORMAT_KEYWORD_WARNING, 1)?;
    }
    Ok(result)
}

static METHODS: PyDefSlice<PyMethodDef> = PyDefSlice::new(&[
    COPY_METHOD,
    DEEPCOPY_METHOD,
    method0!(OffsetDateTime, __reduce__, c""),
    classmethod_kwargs!(OffsetDateTime, now, doc::OFFSETDATETIME_NOW),
    method1!(OffsetDateTime, exact_eq, doc::EXACTTIME_EXACT_EQ),
    method1!(OffsetDateTime, strict_eq, doc::EXACTTIME_STRICT_EQ),
    method0!(OffsetDateTime, to_stdlib, doc::BASICCONVERSIONS_TO_STDLIB),
    method0!(
        OffsetDateTime,
        to_instant,
        doc::EXACTANDLOCALTIME_TO_INSTANT
    ),
    method0!(OffsetDateTime, to_plain, doc::EXACTANDLOCALTIME_TO_PLAIN),
    method1!(OffsetDateTime, to_tz, doc::EXACTTIME_TO_TZ),
    method_vararg!(
        OffsetDateTime,
        to_fixed_offset,
        doc::EXACTTIME_TO_FIXED_OFFSET
    ),
    method0!(OffsetDateTime, to_system_tz, doc::EXACTTIME_TO_SYSTEM_TZ),
    method_kwargs!(OffsetDateTime, assume_tz, doc::OFFSETDATETIME_ASSUME_TZ),
    method0!(OffsetDateTime, date, doc::LOCALTIME_DATE),
    method0!(OffsetDateTime, time, doc::LOCALTIME_TIME),
    method0!(OffsetDateTime, day_of_week, doc::LOCALTIME_DAY_OF_WEEK),
    method0!(OffsetDateTime, day_of_year, doc::LOCALTIME_DAY_OF_YEAR),
    method0!(OffsetDateTime, days_in_month, doc::LOCALTIME_DAYS_IN_MONTH),
    method0!(OffsetDateTime, days_in_year, doc::LOCALTIME_DAYS_IN_YEAR),
    method0!(OffsetDateTime, in_leap_year, doc::LOCALTIME_IN_LEAP_YEAR),
    method_kwargs!(OffsetDateTime, start_of, doc::OFFSETDATETIME_START_OF),
    method_kwargs!(OffsetDateTime, end_of, doc::OFFSETDATETIME_END_OF),
    method0!(
        OffsetDateTime,
        format_rfc2822,
        doc::OFFSETDATETIME_FORMAT_RFC2822
    ),
    classmethod1!(
        OffsetDateTime,
        parse_rfc2822,
        doc::OFFSETDATETIME_PARSE_RFC2822
    ),
    method_kwargs!(OffsetDateTime, format_iso, doc::OFFSETDATETIME_FORMAT_ISO),
    classmethod1!(OffsetDateTime, parse_iso, doc::OFFSETDATETIME_PARSE_ISO),
    method_kwargs!(OffsetDateTime, timestamp, doc::EXACTTIME_TIMESTAMP),
    method0!(
        OffsetDateTime,
        timestamp_millis,
        doc::EXACTTIME_TIMESTAMP_MILLIS
    ),
    method0!(
        OffsetDateTime,
        timestamp_nanos,
        doc::EXACTTIME_TIMESTAMP_NANOS
    ),
    classmethod_kwargs!(
        OffsetDateTime,
        from_timestamp,
        doc::OFFSETDATETIME_FROM_TIMESTAMP
    ),
    classmethod_kwargs!(
        OffsetDateTime,
        from_timestamp_millis,
        doc::OFFSETDATETIME_FROM_TIMESTAMP_MILLIS
    ),
    classmethod_kwargs!(
        OffsetDateTime,
        from_timestamp_nanos,
        doc::OFFSETDATETIME_FROM_TIMESTAMP_NANOS
    ),
    method_kwargs!(OffsetDateTime, replace, doc::OFFSETDATETIME_REPLACE),
    method_kwargs!(
        OffsetDateTime,
        replace_date,
        doc::OFFSETDATETIME_REPLACE_DATE
    ),
    method_kwargs!(
        OffsetDateTime,
        replace_time,
        doc::OFFSETDATETIME_REPLACE_TIME
    ),
    method_kwargs!(OffsetDateTime, add, doc::OFFSETDATETIME_ADD),
    method_kwargs!(OffsetDateTime, subtract, doc::OFFSETDATETIME_SUBTRACT),
    method1!(OffsetDateTime, difference, doc::EXACTTIME_DIFFERENCE),
    method_kwargs!(OffsetDateTime, round, doc::OFFSETDATETIME_ROUND),
    method_kwargs!(OffsetDateTime, since, doc::OFFSETDATETIME_SINCE),
    method_kwargs!(OffsetDateTime, until, doc::OFFSETDATETIME_UNTIL),
    method1!(OffsetDateTime, format, doc::OFFSETDATETIME_FORMAT),
    method1!(OffsetDateTime, __format__, c""),
    classmethod_kwargs!(OffsetDateTime, parse, doc::OFFSETDATETIME_PARSE),
    classmethod_kwargs!(
        OffsetDateTime,
        __get_pydantic_core_schema__,
        doc::PYDANTIC_SCHEMA
    ),
    PyMethodDef::zeroed(),
]);

fn year(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.date.year.get().to_py()
}

fn month(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.date.month.get().to_py()
}

fn day(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.date.day.to_py()
}

fn hour(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.time.hour.to_py()
}

fn minute(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.time.minute.to_py()
}

fn second(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.time.second.to_py()
}

fn nanosecond(_: PyType, slf: OffsetDateTime) -> PyReturn {
    slf.time.subsec.get().to_py()
}

fn offset(cls: PyClass<OffsetDateTime>, slf: OffsetDateTime) -> PyReturn {
    slf.offset.to_delta().to_obj(*cls.state().time_delta_type)
}

static GETSETTERS: PyDefSlice<PyGetSetDef> = PyDefSlice::new(&[
    getter!(OffsetDateTime, year, doc::LOCALTIME_YEAR),
    getter!(OffsetDateTime, month, doc::LOCALTIME_MONTH),
    getter!(OffsetDateTime, day, doc::LOCALTIME_DAY),
    getter!(OffsetDateTime, hour, doc::LOCALTIME_HOUR),
    getter!(OffsetDateTime, minute, doc::LOCALTIME_MINUTE),
    getter!(OffsetDateTime, second, doc::LOCALTIME_SECOND),
    getter!(OffsetDateTime, nanosecond, doc::LOCALTIME_NANOSECOND),
    getter!(OffsetDateTime, offset, doc::EXACTANDLOCALTIME_OFFSET),
    PyGetSetDef {
        name: NULL(),
        get: None,
        set: None,
        doc: NULL(),
        closure: NULL(),
    },
]);

pub(crate) static SPEC: PyDefCell<PyType_Spec> = PyDefCell::new(type_spec::<OffsetDateTime>(
    c"whenever.OffsetDateTime",
    &SLOTS,
));
