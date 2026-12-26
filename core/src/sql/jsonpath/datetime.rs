//! Metody dat i czasu w `jsonpath`: `.datetime()`, `.date()`, `.time()`, `.time_tz()`, `.timestamp()`, `.timestamp_tz()`.
//!
//! Tekst jest czytany według wzorca z argumentu `.datetime("...")` albo według pierwszego pasującego wzorca ISO, a potem zamieniany
//! na typ metody. Zamiana i porównanie, które wymagają strefy sesji, działają tylko w funkcjach `jsonb_path_*_tz`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use super::super::datetime::{DAY, check_date, check_timestamp, date_text, round_us, time_text};
use super::super::format::{Moment, Template};
use super::super::zone;
use super::{Ctx, Lit, Method};
use crate::error::{Result, sql_err};

/// Wzorce próbowane po kolei, gdy `.datetime()` nie ma argumentu (kolejność jak w PostgreSQL). `T` w środku pisze `to_jsonb`.
static ISO: LazyLock<Vec<Template>> = LazyLock::new(|| {
    [
        "yyyy-mm-dd",
        "HH24:MI:SS.USTZ",
        "HH24:MI:SSTZ",
        "HH24:MI:SS.US",
        "HH24:MI:SS",
        "yyyy-mm-dd HH24:MI:SS.USTZ",
        "yyyy-mm-dd HH24:MI:SSTZ",
        "yyyy-mm-dd\"T\"HH24:MI:SS.USTZ",
        "yyyy-mm-dd\"T\"HH24:MI:SSTZ",
        "yyyy-mm-dd HH24:MI:SS.US",
        "yyyy-mm-dd HH24:MI:SS",
        "yyyy-mm-dd\"T\"HH24:MI:SS.US",
        "yyyy-mm-dd\"T\"HH24:MI:SS",
    ]
    .iter()
    .filter_map(|p| Template::standard(p).ok())
    .collect()
});

const SECOND: i64 = 1_000_000;

/// Nazwa typu z `.type()`.
pub(super) fn type_name(m: Moment) -> &'static str {
    match m {
        Moment::Date(_) => "date",
        Moment::Time(_) => "time without time zone",
        Moment::TimeTz(..) => "time with time zone",
        Moment::Timestamp(_) => "timestamp without time zone",
        Moment::TimestampTz(..) => "timestamp with time zone",
    }
}

/// Tekst ISO 8601, jak w JSON-ie. Chwila ze strefą zachowuje przesunięcie, z którym ją podano.
pub(super) fn text(m: Moment) -> String {
    match m {
        Moment::Date(d) => date_text(d),
        Moment::Time(t) => time_text(t),
        Moment::TimeTz(t, offset) => time_text(t) + &zone::offset_text(offset, true),
        Moment::Timestamp(us) if !super::super::datetime::is_finite(us) => super::super::datetime::timestamp_text(us),
        Moment::Timestamp(us) => format!("{}T{}", date_text(us.div_euclid(DAY) as i32), time_text(us.rem_euclid(DAY))),
        Moment::TimestampTz(us, offset) => zone::zoned_text(us, offset, true),
    }
}

/// Zamiana zależna od strefy sesji: tylko w funkcjach `*_tz`. Tego błędu nie tłumi nawet `silent` (jak w PostgreSQL).
fn needs_zone(ctx: &Ctx, from: &str, to: &str) -> Result<()> {
    if ctx.tz {
        return Ok(());
    }
    let e = sql_err("0A000", format!("cannot convert value from {from} to {to} without time zone usage"));
    Err(ctx.hard(e.with_hint("Use *_tz() function for time zone support.")))
}

/// Czas na zegarze sesji → chwila i przesunięcie strefy.
fn in_session(local: i64) -> (i64, i64) {
    let us = zone::to_utc(local);
    (us, (local - us) / SECOND)
}

pub(super) fn convert(input: &str, method: Method, arg: Option<&Lit>, ctx: &Ctx) -> Result<Moment> {
    let name = method.name();
    let found = match arg {
        Some(Lit::Str(pattern)) => {
            // zły wzorzec to błąd ścieżki, nie danych
            let template = Template::standard(pattern).map_err(|e| ctx.hard(e))?;
            Some(template.read(input)?)
        }
        _ => ISO.iter().find_map(|t| t.read(input).ok()),
    };
    let unknown = || {
        let e = sql_err("22031", format!("{name} format is not recognized: \"{input}\""));
        if method == Method::Datetime { e.with_hint("Use a datetime template argument to specify the input data format.") } else { e }
    };
    let precision = match arg {
        Some(Lit::Num(n)) => match n.to_i64().and_then(|n| i32::try_from(n).ok()) {
            Some(n) => Some(n.clamp(0, 6) as u8),
            None => {
                let msg = format!("time precision of jsonpath item method .{name}() is out of range for type integer");
                return Err(sql_err("22031", msg));
            }
        },
        _ => None,
    };
    let round = |us: i64| precision.map_or(us, |p| round_us(us, p));
    let found = found.ok_or_else(unknown)?;
    Ok(match method {
        Method::Date => Moment::Date(match found {
            Moment::Date(d) => d,
            Moment::Timestamp(us) => check_date(us.div_euclid(DAY))?,
            Moment::TimestampTz(us, _) => {
                needs_zone(ctx, "timestamptz", "date")?;
                check_date(zone::to_local(us).div_euclid(DAY))?
            }
            Moment::Time(_) | Moment::TimeTz(..) => return Err(unknown()),
        }),
        Method::Time => Moment::Time(round(match found {
            Moment::Time(t) => t,
            Moment::TimeTz(t, _) => {
                needs_zone(ctx, "timetz", "time")?;
                t
            }
            Moment::Timestamp(us) => us.rem_euclid(DAY),
            Moment::TimestampTz(us, _) => {
                needs_zone(ctx, "timestamptz", "time")?;
                zone::to_local(us).rem_euclid(DAY)
            }
            Moment::Date(_) => return Err(unknown()),
        })),
        Method::TimeTz => {
            let (t, offset) = match found {
                Moment::TimeTz(t, offset) => (t, offset),
                Moment::Time(t) => {
                    needs_zone(ctx, "time", "timetz")?;
                    (t, offset_today(t))
                }
                // PostgreSQL nie wymaga tu funkcji `*_tz`, choć bierze strefę sesji
                Moment::TimestampTz(us, _) => (zone::to_local(us).rem_euclid(DAY), zone::session_offset(us).0),
                Moment::Date(_) | Moment::Timestamp(_) => return Err(unknown()),
            };
            Moment::TimeTz(round(t), offset)
        }
        Method::Timestamp => Moment::Timestamp(check_timestamp(round(match found {
            Moment::Date(d) => super::super::datetime::midnight(d),
            Moment::Timestamp(us) => us,
            Moment::TimestampTz(us, _) => {
                needs_zone(ctx, "timestamptz", "timestamp")?;
                zone::to_local(us)
            }
            Moment::Time(_) | Moment::TimeTz(..) => return Err(unknown()),
        }))?),
        Method::TimestampTz => {
            let (us, offset) = match found {
                Moment::Date(d) => {
                    needs_zone(ctx, "date", "timestamptz")?;
                    in_session(super::super::datetime::midnight(d))
                }
                Moment::Timestamp(us) => {
                    needs_zone(ctx, "timestamp", "timestamptz")?;
                    in_session(us)
                }
                Moment::TimestampTz(us, offset) => (us, offset),
                Moment::Time(_) | Moment::TimeTz(..) => return Err(unknown()),
            };
            Moment::TimestampTz(check_timestamp(round(us))?, offset)
        }
        _ => found,
    })
}

/// Przesunięcie strefy sesji dla godziny `time` dzisiejszego dnia (sama godzina nie mówi, czy to lato, czy zima).
fn offset_today(time: i64) -> i64 {
    super::super::datetime::TimeTz::in_session(time).offset.into()
}

/// Kolejność dwóch dat lub czasów; `None` = nieporównywalne (data z samą godziną).
pub(super) fn compare(a: Moment, b: Moment, ctx: &Ctx) -> Result<Option<Ordering>> {
    use Moment::*;
    // równe są tylko te same godziny w tej samej strefie; przy tej samej chwili najpierw strefa wschodnia
    let timetz = |(x, ox): (i64, i64), (y, oy): (i64, i64)| (x - ox * SECOND, -ox).cmp(&(y - oy * SECOND, -oy));
    Ok(Some(match (a, b) {
        (Date(x), Date(y)) => x.cmp(&y),
        (Time(x), Time(y)) | (Timestamp(x), Timestamp(y)) | (TimestampTz(x, _), TimestampTz(y, _)) => x.cmp(&y),
        (TimeTz(x, ox), TimeTz(y, oy)) => timetz((x, ox), (y, oy)),
        (Date(x), Timestamp(y)) => super::super::datetime::midnight(x).cmp(&y),
        (Date(x), TimestampTz(y, _)) => {
            needs_zone(ctx, "date", "timestamptz")?;
            zone::to_utc(super::super::datetime::midnight(x)).cmp(&y)
        }
        (Timestamp(x), TimestampTz(y, _)) => {
            needs_zone(ctx, "timestamp", "timestamptz")?;
            zone::to_utc(x).cmp(&y)
        }
        (Time(x), TimeTz(y, oy)) => {
            needs_zone(ctx, "time", "timetz")?;
            timetz((x, offset_today(x)), (y, oy))
        }
        (Timestamp(_), Date(_)) | (TimestampTz(..), Date(_) | Timestamp(_)) | (TimeTz(..), Time(_)) => {
            return Ok(compare(b, a, ctx)?.map(Ordering::reverse));
        }
        (Date(_) | Timestamp(_) | TimestampTz(..), Time(_) | TimeTz(..)) | (Time(_) | TimeTz(..), Date(_) | Timestamp(_) | TimestampTz(..)) => {
            return Ok(None);
        }
    }))
}
