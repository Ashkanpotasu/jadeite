//! Funkcje wbudowane opisane tabelą (0.11.0, 23b): nazwa, typy argumentów, typ wyniku. Wariant wybierają te same reguły co przy
//! funkcjach użytkownika ([`routine::narrow`]), więc nowa funkcja to wiersz w [`TABLE`] i gałąź w [`eval`].
//!
//! Inaczej niż starsze funkcje z `func.rs` nie zajmują nazwy: użytkownik może mieć własną `factorial(integer)`, a wtedy wygrywa
//! wariant lepiej pasujący do argumentów, jak w PostgreSQL.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::array::Array;
use super::ast::BinOp;
use super::collation::{Collation, Derivation};
use super::datetime::{self, DAY};
use super::expr::{Bound, Ty, Typed, coerce, output, typed};
use super::func::{Call, Scalar, random, seed};
use super::interval::{self, IntervalFields};
use super::money::{self, MoneyFn};
use super::geo::GeoKind;
use super::geofn::{self, GeoFn};
use super::mac::{self, MacFn};
use super::net::{self, NetFn};
use super::xmlfn::{self, XmlFn};
use super::numeric::Numeric;
use super::oid::{Reg, RegKind};
use super::routine;
use super::settings;
use super::types::{DataType, Value};
use super::zone::{self, Dependence, Zone};
use super::{format, parser};
use crate::error::{Error, Result, sql_err};
use crate::{interrupt, notify};

const I4: DataType = DataType::Integer;
const I8: DataType = DataType::BigInt;
const NUM: DataType = DataType::Numeric(None);
const F8: DataType = DataType::Double;
const TXT: DataType = DataType::Text;
const BYT: DataType = DataType::Bytea;
const BOO: DataType = DataType::Boolean;
const DAT: DataType = DataType::Date;
const TIM: DataType = DataType::Time(6);
const TS: DataType = DataType::Timestamp(6);
const TZ: DataType = DataType::Timestamptz(6);
const IV: DataType = DataType::Interval(IntervalFields::All, None);
const UID: DataType = DataType::Uuid;
const CLK: DataType = DataType::TimeTz(6);
const NET: DataType = DataType::Inet;
const CID: DataType = DataType::Cidr;
const XML: DataType = DataType::Xml;
const XMLS: DataType = DataType::Xml.array_of();
const PNT: DataType = DataType::Geo(GeoKind::Point);
const SEG: DataType = DataType::Geo(GeoKind::Segment);
const PTH: DataType = DataType::Geo(GeoKind::Path);
const BOX: DataType = DataType::Geo(GeoKind::Box);
const POL: DataType = DataType::Geo(GeoKind::Polygon);
const LIN: DataType = DataType::Geo(GeoKind::Line);
const CIR: DataType = DataType::Geo(GeoKind::Circle);
const TXTS: DataType = DataType::Text.array_of();

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum F {
    Gcd, Lcm, Div, Factorial, Scale, MinScale, TrimScale, ToHex, ToBin, ToOct, ToNumber,
    RandomRange, RandomNormal, SetSeed,
    Sinh, Cosh, Tanh, Asinh, Acosh, Atanh, Cot, Sind, Cosd, Tand, Cotd, Asind, Acosd, Atand, Atan2d,
    Translate, QuoteIdent, QuoteLiteral, QuoteNullable, Unistr, Normalize, IsNormalized, Casefold, ParseIdent,
    Length, Sha224, Sha256, Sha384, Sha512, Crc32, Crc32c, BitCount, GetByte, SetByte, GetBit, SetBit,
    Btrim, Ltrim, Rtrim, Substring, Position, Overlay, Reverse, ConvertTo, ConvertFrom, Encoding,
    MakeDate, MakeTime, MakeTimestamp, MakeTimestamptz, DateBin, ClockTimestamp, TimeOfDay, IsFinite, Overlaps,
    UuidVersion, UuidTimestamp, UuidSend, Sleep, SleepFor, SleepUntil,
    /// `num_nulls`; `true` = `num_nonnulls`.
    CountNulls(bool),
    /// To samo z `VARIADIC tablica`.
    CountNullsIn(bool),
    CurrentSetting, SetConfig,
    Notify, NotifyUsage, Channels,
    Erf, Erfc, Gamma, Lgamma,
    /// `txid_current` i `txid_current_if_assigned`; liczy je `func::eval_call`.
    Transaction { assign: bool },
    ColumnSize, NameWithOid,
    /// Funkcje i operatory adresów.
    Net(NetFn),
    Mac(MacFn),
    Geo(GeoFn),
    Money(MoneyFn),
    Xml(XmlFn),
}

struct Sig {
    f: F,
    args: &'static [DataType],
    result: DataType,
}

type Row = (&'static str, &'static [DataType], DataType, F);

const TABLE: &[Row] = &[
    ("gcd", &[I4, I4], I4, F::Gcd), ("gcd", &[I8, I8], I8, F::Gcd), ("gcd", &[NUM, NUM], NUM, F::Gcd),
    ("lcm", &[I4, I4], I4, F::Lcm), ("lcm", &[I8, I8], I8, F::Lcm), ("lcm", &[NUM, NUM], NUM, F::Lcm),
    ("div", &[NUM, NUM], NUM, F::Div),
    ("factorial", &[I8], NUM, F::Factorial),
    ("scale", &[NUM], I4, F::Scale), ("min_scale", &[NUM], I4, F::MinScale), ("trim_scale", &[NUM], NUM, F::TrimScale),
    ("to_hex", &[I4], TXT, F::ToHex), ("to_hex", &[I8], TXT, F::ToHex),
    ("to_bin", &[I4], TXT, F::ToBin), ("to_bin", &[I8], TXT, F::ToBin),
    ("to_oct", &[I4], TXT, F::ToOct), ("to_oct", &[I8], TXT, F::ToOct),
    ("to_number", &[TXT, TXT], NUM, F::ToNumber),
    ("random", &[I4, I4], I4, F::RandomRange), ("random", &[I8, I8], I8, F::RandomRange), ("random", &[NUM, NUM], NUM, F::RandomRange),
    ("random", &[DAT, DAT], DAT, F::RandomRange), ("random", &[TS, TS], TS, F::RandomRange), ("random", &[TZ, TZ], TZ, F::RandomRange),
    ("random_normal", &[], F8, F::RandomNormal), ("random_normal", &[F8], F8, F::RandomNormal),
    ("random_normal", &[F8, F8], F8, F::RandomNormal),
    ("setseed", &[F8], TXT, F::SetSeed),
    ("sinh", &[F8], F8, F::Sinh), ("cosh", &[F8], F8, F::Cosh), ("tanh", &[F8], F8, F::Tanh),
    ("asinh", &[F8], F8, F::Asinh), ("acosh", &[F8], F8, F::Acosh), ("atanh", &[F8], F8, F::Atanh), ("cot", &[F8], F8, F::Cot),
    ("sind", &[F8], F8, F::Sind), ("cosd", &[F8], F8, F::Cosd), ("tand", &[F8], F8, F::Tand), ("cotd", &[F8], F8, F::Cotd),
    ("asind", &[F8], F8, F::Asind), ("acosd", &[F8], F8, F::Acosd), ("atand", &[F8], F8, F::Atand), ("atan2d", &[F8, F8], F8, F::Atan2d),
    ("erf", &[F8], F8, F::Erf), ("erfc", &[F8], F8, F::Erfc), ("gamma", &[F8], F8, F::Gamma), ("lgamma", &[F8], F8, F::Lgamma),
    ("txid_current", &[], I8, F::Transaction { assign: true }), ("txid_current_if_assigned", &[], I8, F::Transaction { assign: false }),
    ("pg_current_xact_id", &[], I8, F::Transaction { assign: true }), ("pg_current_xact_id_if_assigned", &[], I8, F::Transaction { assign: false }),
    ("translate", &[TXT, TXT, TXT], TXT, F::Translate),
    ("nameconcatoid", &[TXT, DataType::Oid], TXT, F::NameWithOid), ("quote_ident", &[TXT], TXT, F::QuoteIdent), ("quote_literal", &[TXT], TXT, F::QuoteLiteral),
    ("quote_nullable", &[TXT], TXT, F::QuoteNullable), ("unistr", &[TXT], TXT, F::Unistr),
    ("normalize", &[TXT], TXT, F::Normalize), ("normalize", &[TXT, TXT], TXT, F::Normalize),
    ("is_normalized", &[TXT], BOO, F::IsNormalized), ("is_normalized", &[TXT, TXT], BOO, F::IsNormalized),
    ("casefold", &[TXT], TXT, F::Casefold),
    ("parse_ident", &[TXT], TXTS, F::ParseIdent), ("parse_ident", &[TXT, BOO], TXTS, F::ParseIdent),
    ("length", &[BYT], I4, F::Length),
    ("sha224", &[BYT], BYT, F::Sha224), ("sha256", &[BYT], BYT, F::Sha256), ("sha384", &[BYT], BYT, F::Sha384), ("sha512", &[BYT], BYT, F::Sha512),
    ("crc32", &[BYT], I8, F::Crc32), ("crc32c", &[BYT], I8, F::Crc32c),
    ("bit_count", &[BYT], I8, F::BitCount),
    ("get_byte", &[BYT, I4], I4, F::GetByte), ("set_byte", &[BYT, I4, I4], BYT, F::SetByte),
    ("get_bit", &[BYT, I8], I4, F::GetBit), ("set_bit", &[BYT, I8, I4], BYT, F::SetBit),
    ("btrim", &[BYT, BYT], BYT, F::Btrim), ("ltrim", &[BYT, BYT], BYT, F::Ltrim), ("rtrim", &[BYT, BYT], BYT, F::Rtrim),
    ("substring", &[BYT, I4], BYT, F::Substring), ("substring", &[BYT, I4, I4], BYT, F::Substring),
    ("substr", &[BYT, I4], BYT, F::Substring), ("substr", &[BYT, I4, I4], BYT, F::Substring),
    ("position", &[BYT, BYT], I4, F::Position),
    ("overlay", &[BYT, BYT, I4], BYT, F::Overlay), ("overlay", &[BYT, BYT, I4, I4], BYT, F::Overlay),
    ("reverse", &[BYT], BYT, F::Reverse),
    ("convert_to", &[TXT, TXT], BYT, F::ConvertTo), ("convert_from", &[BYT, TXT], TXT, F::ConvertFrom),
    ("pg_client_encoding", &[], TXT, F::Encoding),
    ("pg_notify", &[TXT, TXT], TXT, F::Notify), ("pg_notification_queue_usage", &[], F8, F::NotifyUsage),
    // tablica pod nazwą funkcji zwracającej wiersze (`srf.rs`)
    ("pg_listening_channels", &[], TXTS, F::Channels),
    ("make_date", &[I4, I4, I4], DAT, F::MakeDate), ("make_time", &[I4, I4, F8], TIM, F::MakeTime),
    ("make_timestamp", &[I4, I4, I4, I4, I4, F8], TS, F::MakeTimestamp),
    ("make_timestamptz", &[I4, I4, I4, I4, I4, F8], TZ, F::MakeTimestamptz),
    ("make_timestamptz", &[I4, I4, I4, I4, I4, F8, TXT], TZ, F::MakeTimestamptz),
    ("date_bin", &[IV, TS, TS], TS, F::DateBin), ("date_bin", &[IV, TZ, TZ], TZ, F::DateBin),
    ("clock_timestamp", &[], TZ, F::ClockTimestamp), ("timeofday", &[], TXT, F::TimeOfDay),
    ("isfinite", &[DAT], BOO, F::IsFinite), ("isfinite", &[TS], BOO, F::IsFinite),
    ("isfinite", &[TZ], BOO, F::IsFinite), ("isfinite", &[IV], BOO, F::IsFinite),
    ("overlaps", &[TIM, TIM, TIM, TIM], BOO, F::Overlaps), ("overlaps", &[TIM, IV, TIM, IV], BOO, F::Overlaps),
    ("overlaps", &[TIM, TIM, TIM, IV], BOO, F::Overlaps), ("overlaps", &[TIM, IV, TIM, TIM], BOO, F::Overlaps),
    ("overlaps", &[TS, TS, TS, TS], BOO, F::Overlaps), ("overlaps", &[TS, IV, TS, IV], BOO, F::Overlaps),
    ("overlaps", &[TS, TS, TS, IV], BOO, F::Overlaps), ("overlaps", &[TS, IV, TS, TS], BOO, F::Overlaps),
    ("overlaps", &[TZ, TZ, TZ, TZ], BOO, F::Overlaps), ("overlaps", &[TZ, IV, TZ, IV], BOO, F::Overlaps),
    ("overlaps", &[TZ, TZ, TZ, IV], BOO, F::Overlaps), ("overlaps", &[TZ, IV, TZ, TZ], BOO, F::Overlaps),
    ("overlaps", &[CLK, CLK, CLK, CLK], BOO, F::Overlaps),
    ("xmlcomment", &[TXT], XML, F::Xml(XmlFn::Comment)), ("xmltext", &[TXT], XML, F::Xml(XmlFn::Text)),
    ("xml_is_well_formed", &[TXT], BOO, F::Xml(XmlFn::WellFormed { document: false })),
    ("xml_is_well_formed_content", &[TXT], BOO, F::Xml(XmlFn::WellFormed { document: false })),
    ("xml_is_well_formed_document", &[TXT], BOO, F::Xml(XmlFn::WellFormed { document: true })),
    ("xpath", &[TXT, XML], XMLS, F::Xml(XmlFn::Select { exists: false })), ("xpath", &[TXT, XML, TXTS], XMLS, F::Xml(XmlFn::Select { exists: false })),
    ("xpath_exists", &[TXT, XML], BOO, F::Xml(XmlFn::Select { exists: true })), ("xpath_exists", &[TXT, XML, TXTS], BOO, F::Xml(XmlFn::Select { exists: true })),
    ("xmlexists", &[TXT, XML], BOO, F::Xml(XmlFn::Select { exists: true })),
    ("cash_words", &[DataType::Money], TXT, F::Money(MoneyFn::Words)),
    ("abbrev", &[NET], TXT, F::Net(NetFn::Abbrev)), ("abbrev", &[CID], TXT, F::Net(NetFn::Abbrev)),
    ("broadcast", &[NET], NET, F::Net(NetFn::Broadcast)), ("family", &[NET], I4, F::Net(NetFn::Family)), ("host", &[NET], TXT, F::Net(NetFn::Host)),
    ("hostmask", &[NET], NET, F::Net(NetFn::HostMask)), ("netmask", &[NET], NET, F::Net(NetFn::NetMask)), ("masklen", &[NET], I4, F::Net(NetFn::MaskLen)),
    ("network", &[NET], CID, F::Net(NetFn::Network)), ("inet_merge", &[NET, NET], CID, F::Net(NetFn::Merge)),
    ("trunc", &[DataType::MacAddr], DataType::MacAddr, F::Mac(MacFn::Trunc)), ("trunc", &[DataType::MacAddr8], DataType::MacAddr8, F::Mac(MacFn::Trunc)),
    ("area", &[BOX], F8, F::Geo(GeoFn::Area)), ("area", &[PTH], F8, F::Geo(GeoFn::Area)), ("area", &[CIR], F8, F::Geo(GeoFn::Area)),
    ("width", &[BOX], F8, F::Geo(GeoFn::Extent { vertical: false })), ("height", &[BOX], F8, F::Geo(GeoFn::Extent { vertical: true })),
    ("diagonal", &[BOX], SEG, F::Geo(GeoFn::Convert(GeoKind::Segment))), ("bound_box", &[BOX, BOX], BOX, F::Geo(GeoFn::BoundBox)),
    ("diameter", &[CIR], F8, F::Geo(GeoFn::Diameter)), ("radius", &[CIR], F8, F::Geo(GeoFn::Radius)),
    ("center", &[BOX], PNT, F::Geo(GeoFn::Center)), ("center", &[CIR], PNT, F::Geo(GeoFn::Center)),
    ("length", &[SEG], F8, F::Geo(GeoFn::Length)), ("length", &[PTH], F8, F::Geo(GeoFn::Length)),
    ("npoints", &[PTH], I4, F::Geo(GeoFn::Points)), ("npoints", &[POL], I4, F::Geo(GeoFn::Points)),
    ("isclosed", &[PTH], BOO, F::Geo(GeoFn::IsClosed(true))), ("isopen", &[PTH], BOO, F::Geo(GeoFn::IsClosed(false))),
    ("pclose", &[PTH], PTH, F::Geo(GeoFn::Close(true))), ("popen", &[PTH], PTH, F::Geo(GeoFn::Close(false))),
    ("slope", &[PNT, PNT], F8, F::Geo(GeoFn::Slope)),
    ("isvertical", &[PNT, PNT], BOO, F::Geo(GeoFn::Level { vertical: true })), ("ishorizontal", &[PNT, PNT], BOO, F::Geo(GeoFn::Level { vertical: false })),
    ("isvertical", &[SEG], BOO, F::Geo(GeoFn::Level { vertical: true })), ("ishorizontal", &[SEG], BOO, F::Geo(GeoFn::Level { vertical: false })),
    ("isvertical", &[LIN], BOO, F::Geo(GeoFn::Level { vertical: true })), ("ishorizontal", &[LIN], BOO, F::Geo(GeoFn::Level { vertical: false })),
    ("isparallel", &[SEG, SEG], BOO, F::Geo(GeoFn::Parallel)), ("isparallel", &[LIN, LIN], BOO, F::Geo(GeoFn::Parallel)),
    ("isperp", &[SEG, SEG], BOO, F::Geo(GeoFn::Perpendicular)), ("isperp", &[LIN, LIN], BOO, F::Geo(GeoFn::Perpendicular)),
    ("point", &[F8, F8], PNT, F::Geo(GeoFn::MakePoint)), ("point", &[SEG], PNT, F::Geo(GeoFn::Center)), ("point", &[BOX], PNT, F::Geo(GeoFn::Center)),
    ("point", &[POL], PNT, F::Geo(GeoFn::Center)), ("point", &[CIR], PNT, F::Geo(GeoFn::Center)),
    ("lseg", &[PNT, PNT], SEG, F::Geo(GeoFn::Make(GeoKind::Segment))), ("lseg", &[BOX], SEG, F::Geo(GeoFn::Convert(GeoKind::Segment))),
    ("line", &[PNT, PNT], LIN, F::Geo(GeoFn::Make(GeoKind::Line))),
    ("box", &[PNT, PNT], BOX, F::Geo(GeoFn::Make(GeoKind::Box))), ("box", &[PNT], BOX, F::Geo(GeoFn::Convert(GeoKind::Box))),
    ("box", &[POL], BOX, F::Geo(GeoFn::Convert(GeoKind::Box))), ("box", &[CIR], BOX, F::Geo(GeoFn::Convert(GeoKind::Box))),
    ("path", &[POL], PTH, F::Geo(GeoFn::Convert(GeoKind::Path))),
    ("polygon", &[BOX], POL, F::Geo(GeoFn::Convert(GeoKind::Polygon))), ("polygon", &[PTH], POL, F::Geo(GeoFn::Convert(GeoKind::Polygon))),
    ("polygon", &[CIR], POL, F::Geo(GeoFn::Convert(GeoKind::Polygon))), ("polygon", &[I4, CIR], POL, F::Geo(GeoFn::RegularPolygon)),
    ("circle", &[PNT, F8], CIR, F::Geo(GeoFn::MakeCircle)), ("circle", &[BOX], CIR, F::Geo(GeoFn::Convert(GeoKind::Circle))),
    ("circle", &[POL], CIR, F::Geo(GeoFn::Convert(GeoKind::Circle))),
    ("macaddr8_set7bit", &[DataType::MacAddr8], DataType::MacAddr8, F::Mac(MacFn::SetSeventhBit)),
    ("inet_same_family", &[NET, NET], BOO, F::Net(NetFn::SameFamily)),
    ("set_masklen", &[NET, I4], NET, F::Net(NetFn::SetMaskLen)), ("set_masklen", &[CID, I4], CID, F::Net(NetFn::SetMaskLen)),
    ("uuid_extract_version", &[UID], DataType::SmallInt, F::UuidVersion), ("uuid_extract_timestamp", &[UID], TZ, F::UuidTimestamp),
    ("uuid_send", &[UID], BYT, F::UuidSend),
    ("current_setting", &[TXT], TXT, F::CurrentSetting), ("current_setting", &[TXT, BOO], TXT, F::CurrentSetting),
    ("set_config", &[TXT, TXT, BOO], TXT, F::SetConfig),
    // funkcje bez wyniku (`void`) dają pusty tekst, jak w PostgreSQL
    ("pg_sleep", &[F8], TXT, F::Sleep), ("pg_sleep_for", &[IV], TXT, F::SleepFor), ("pg_sleep_until", &[TZ], TXT, F::SleepUntil),
];

/// Funkcje z dowolną liczbą argumentów dowolnego typu.
/// Funkcje z argumentem dowolnego typu, więc spoza [`TABLE`].
const ANY: &[&str] = &["pg_column_size"];
const VARIADIC: &[&str] = &["num_nulls", "num_nonnulls"];

fn variants(name: &str) -> &'static [Sig] {
    static MAP: OnceLock<HashMap<&'static str, Vec<Sig>>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut map: HashMap<&str, Vec<Sig>> = HashMap::new();
        for &(name, args, result, f) in TABLE {
            map.entry(name).or_default().push(Sig { f, args, result });
        }
        map
    });
    map.get(name).map_or(&[], Vec::as_slice)
}

pub fn is_function(name: &str) -> bool {
    VARIADIC.contains(&name) || ANY.contains(&name) || !variants(name).is_empty()
}

/// Wariant na `bytea` funkcji, którą na tekście obsługuje inny moduł (`length`, `substring`...).
pub fn handles_bytes(name: &str, args: &[Typed]) -> bool {
    args.iter().any(|a| a.1 == Ty::Is(BYT)) && variants(name).iter().any(|s| s.args.first() == Some(&BYT))
}

fn choose(name: &str, args: &[Typed]) -> Result<Option<&'static Sig>> {
    let mut left: Vec<&Sig> = variants(name).iter().filter(|s| s.args.len() == args.len() && routine::fits(s.args, args)).collect();
    routine::narrow(&mut left, |s| s.args, args);
    match left[..] {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        _ => {
            let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
            Err(sql_err("42725", format!("function {name}({}) is not unique", types.join(", ")))
                .with_hint("Could not choose a best candidate function. You might need to add explicit type casts."))
        }
    }
}

/// Czy funkcja użytkownika z argumentami typu `types` pasuje lepiej niż nasza?
pub fn yields_to(name: &str, args: &[Typed], types: &[DataType]) -> bool {
    match choose(name, args) {
        _ if VARIADIC.contains(&name) || ANY.contains(&name) => false,
        Ok(None) => true,
        Ok(Some(ours)) if ours.args == types => false,
        Ok(Some(ours)) => {
            let mut left = vec![ours.args, types];
            routine::narrow(&mut left, |t| t, args);
            left == [types]
        }
        Err(_) => false,
    }
}

/// Wiązanie wywołania; `None` = nie ma takiego wariantu.
pub fn bind(name: &str, mut args: Vec<Typed>) -> Result<Option<Typed>> {
    if VARIADIC.contains(&name) {
        if args.is_empty() {
            return Ok(None);
        }
        let args = args.into_iter().map(|a| output(a).map(|(e, _)| e)).collect::<Result<_>>()?;
        return Ok(Some(call(F::CountNulls(name == "num_nonnulls"), args, I4, Derivation::None)));
    }
    if ANY.contains(&name) && args.len() == 1 {
        let (e, _) = output(args.remove(0))?;
        return Ok(Some(call(F::ColumnSize, vec![e], I4, Derivation::None)));
    }
    if matches!(name, "quote_literal" | "quote_nullable")
        && let [(_, Ty::Is(t), _)] = args[..]
        && !t.is_string()
    {
        // wariant `anyelement`: tekst wartości
        zone::depends_on_types(t, TXT);
        let (e, ..) = args.remove(0);
        args.push((Bound::Cast { expr: Box::new(e), to: TXT, explicit: true }, Ty::Is(TXT), Derivation::Default));
    }
    let Some(sig) = choose(name, &args)? else { return Ok(None) };
    let mut out = Vec::with_capacity(args.len());
    let mut deriv = Derivation::for_ty(Ty::Is(sig.result));
    for (a, &to) in args.into_iter().zip(sig.args) {
        let (e, t, d) = coerce(a, to)?;
        if to == TXT && sig.result == TXT {
            deriv = deriv.combine(&d.into_text())?;
        }
        out.push(match t {
            Ty::Is(from) if from.general() != to.general() && !(from.is_string() && to == TXT) => {
                zone::depends_on_types(from, to);
                Bound::Cast { expr: Box::new(e), to, explicit: false }
            }
            _ => e,
        });
    }
    let zoned = match sig.f {
        F::MakeTimestamptz => true,
        F::Overlaps => sig.args[0] == TZ && sig.args.contains(&IV),
        _ => false,
    };
    if zoned {
        zone::depends(Dependence::Session);
    }
    let mut r = call(sig.f, out, sig.result, deriv);
    if let Bound::Call(c) = &mut r.0 {
        c.stable = zoned || matches!(sig.f, F::Encoding | F::CurrentSetting);
    }
    Ok(Some(r))
}

/// `f(VARIADIC tablica)`.
pub fn bind_variadic(name: &str, mut args: Vec<Typed>) -> Option<Result<Typed>> {
    if !VARIADIC.contains(&name) || args.len() != 1 {
        return None;
    }
    let (e, t, _) = args.remove(0);
    if !matches!(t, Ty::Is(t) if t.is_array()) {
        return Some(Err(sql_err("42804", "VARIADIC argument must be an array")));
    }
    Some(Ok(call(F::CountNullsIn(name == "num_nonnulls"), vec![e], I4, Derivation::None)))
}

fn call(f: F, args: Vec<Bound>, t: DataType, d: Derivation) -> Typed {
    (Bound::Call(Box::new(Call { f: Scalar::Table(f), args, collation: Collation::default(), stable: false })), Ty::Is(t), d)
}

/// Operator albo indeks na figurze, już z wybranym wariantem.
pub fn geometric(f: GeoFn, args: Vec<Bound>, result: DataType) -> Typed {
    call(F::Geo(f), args, result, Derivation::None)
}

/// `pg_typeof`: typ jako `regtype`. Spis obiektów jest potrzebny tylko typom użytkownika.
pub fn type_of(ty: Ty, session: Option<&dyn super::expr::Lookup>) -> Result<Typed> {
    let own = |t: DataType| matches!(t.element().unwrap_or(t), DataType::Enum(_) | DataType::Domain(_) | DataType::Composite(_));
    let reg = match (ty, session) {
        // zapisane wyrażenie nie widzi spisu, ale nazwę typu i tak zna
        (Ty::Is(t), Some(s)) if own(t) => match s.dump() {
            Ok(d) => d.reg(RegKind::Type, d.type_oid(t)),
            Err(e) if e.sqlstate() == "0A000" => super::pg::own_reg(t),
            Err(e) => return Err(e),
        },
        (Ty::Is(t), _) => super::pg::builtin_reg(t),
        (Ty::Unknown, _) => Value::Reg(Box::new(Reg { kind: RegKind::Type, oid: 705, text: "unknown".into() })),
    };
    Ok(typed(Bound::Const(reg), Ty::Is(DataType::Reg(RegKind::Type))))
}

/// Wywołanie `typ(wartość)`, np. `date(x)`: w PostgreSQL to rzutowanie. Tylko nazwy, które nie są słowami kluczowymi.
pub fn cast_target(name: &str) -> Option<DataType> {
    Some(match name {
        "bool" => BOO,
        "int2" => DataType::SmallInt,
        "int4" => I4,
        "int8" => I8,
        "float4" => DataType::Real,
        "float8" => F8,
        "text" => TXT,
        "date" => DAT,
        "timetz" => CLK,
        "inet" => NET,
        "cidr" => CID,
        "macaddr" => DataType::MacAddr,
        "macaddr8" => DataType::MacAddr8,
        "timestamptz" => TZ,
        "uuid" => UID,
        "bytea" => BYT,
        "money" => DataType::Money,
        "xml" => DataType::Xml,
        _ if let Some(kind) = GeoKind::from_name(name) => DataType::Geo(kind),
        "json" => DataType::Json,
        "jsonb" => DataType::Jsonb,
        _ => return None,
    })
}

pub fn is_volatile(f: F) -> bool {
    matches!(f, F::SetConfig | F::RandomRange | F::RandomNormal | F::SetSeed | F::ClockTimestamp | F::TimeOfDay | F::Sleep | F::SleepFor | F::SleepUntil | F::Notify | F::NotifyUsage | F::Channels | F::Transaction { .. })
}

// ---------------------------------------------------------------- obliczanie

pub fn eval(f: F, v: &[Value]) -> Result<Value> {
    match f {
        F::Xml(f) if xmlfn::takes_nulls(f) => return xmlfn::eval(f, v),
        F::QuoteNullable if v[0].is_null() => return Ok(Value::Text("NULL".into())),
        F::Geo(GeoFn::SetPart) => return geofn::set_part(v),
        F::CountNulls(present) => return Ok(count(v.iter().filter(|v| v.is_null() != present).count())),
        F::Overlaps => return overlaps(v),
        F::SetConfig => {
            let Some(name) = v[0].as_str() else { return Err(sql_err("22004", "SET requires parameter name")) };
            return settings::set_config(name, v[1].as_str(), v[2] == Value::Boolean(true)).map(Value::Text);
        }
        F::Notify => {
            let (channel, payload) = (v[0].as_str().unwrap_or_default(), v[1].as_str().unwrap_or_default());
            notify::with_session("pg_notify()", |n| n.notify(channel, payload))?;
            return Ok(Value::Text(String::new()));
        }
        F::Channels => {
            let list = notify::with_session("pg_listening_channels()", |n| Ok(n.channels()))?;
            return Ok(Value::Array(Box::new(Array::new(DataType::Text, list.into_iter().map(Value::Text).collect()))));
        }
        _ => {}
    }
    if v.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let s = |i: usize| v[i].as_str().unwrap_or_default();
    let int = |i: usize| v[i].as_i64().unwrap_or_default();
    let x = |i: usize| v[i].as_f64().unwrap_or_default();
    let bytes = |i: usize| if let Value::Bytea(b) = &v[i] { b.as_slice() } else { &[] };
    let done = || Ok(Value::Text(String::new()));
    let text = |s: String| Ok(Value::Text(s));
    match f {
        F::Net(f) => net::eval(f, v),
        F::Mac(f) => mac::eval(f, v),
        F::Geo(f) => geofn::eval(f, v),
        F::Money(f) => money::eval(f, v),
        F::Xml(f) => xmlfn::eval(f, v),
        F::CurrentSetting => {
            let missing_ok = matches!(v.get(1), Some(Value::Boolean(true)));
            Ok(settings::current_setting(s(0), missing_ok)?.map_or(Value::Null, Value::Text))
        }
        F::CountNullsIn(present) => {
            let Value::Array(a) = &v[0] else { return Ok(Value::Null) };
            Ok(count(a.elements().iter().filter(|v| v.is_null() != present).count()))
        }
        F::Gcd | F::Lcm => match (&v[0], &v[1]) {
            (Value::Numeric(a), Value::Numeric(b)) => Ok(Value::Numeric(if f == F::Gcd { gcd_exact(a, b)? } else { lcm_exact(a, b)? })),
            _ => {
                let (a, b) = (i128::from(int(0)).abs(), i128::from(int(1)).abs());
                let g = gcd(a, b);
                fit_int(if f == F::Gcd { g } else if g == 0 { 0 } else { a / g * b }, matches!(v[0], Value::Integer(_)))
            }
        },
        F::Div => {
            let (a, b) = exact2(v);
            let by_zero = || sql_err("22012", "division by zero");
            if a.is_special() || b.is_special() {
                return Ok(Value::Numeric(a.div(b).ok_or_else(by_zero)??.round(0)?));
            }
            let whole = a.sub(&a.rem(b).ok_or_else(by_zero)??)?;
            Ok(Value::Numeric(whole.div(b).ok_or_else(by_zero)??.round(0)?))
        }
        F::Factorial => factorial(int(0)).map(Value::Numeric),
        F::Scale | F::MinScale if exact(&v[0]).is_special() => Ok(Value::Null),
        F::TrimScale if exact(&v[0]).is_special() => Ok(v[0].clone()),
        F::Scale => Ok(count(exact(&v[0]).scale())),
        F::MinScale => Ok(count(min_scale(exact(&v[0])))),
        F::TrimScale => Ok(Value::Numeric(exact(&v[0]).round(min_scale(exact(&v[0])))?)),
        F::ToHex | F::ToBin | F::ToOct => {
            // liczby ujemne w kodzie uzupełnieniowym swojego typu
            let n = match v[0] {
                Value::Integer(n) => u64::from(n as u32),
                _ => int(0) as u64,
            };
            text(match f {
                F::ToHex => format!("{n:x}"),
                F::ToBin => format!("{n:b}"),
                _ => format!("{n:o}"),
            })
        }
        F::ToNumber => format::number::to_number(s(0), s(1)),
        F::RandomRange => random_range(&v[0], &v[1]),
        F::RandomNormal => {
            let (mean, deviation) = (v.first().map_or(0.0, |_| x(0)), v.get(1).map_or(1.0, |_| x(1)));
            // metoda Boxa i Mullera, jak w PostgreSQL
            let (a, b) = (1.0 - random()?, 1.0 - random()?);
            Ok(Value::Double(deviation * (-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).sin() + mean))
        }
        F::SetSeed => {
            if !(-1.0..=1.0).contains(&x(0)) {
                return Err(sql_err("22023", format!("setseed parameter {} is out of allowed range [-1,1]", v[0])));
            }
            seed(x(0))?;
            done()
        }
        F::Sinh | F::Cosh | F::Tanh | F::Asinh | F::Acosh | F::Atanh | F::Cot | F::Sind | F::Cosd | F::Tand | F::Cotd | F::Asind | F::Acosd
        | F::Atand => Ok(Value::Double(trig(f, x(0))?)),
        F::Erf => Ok(Value::Double(libm::erf(x(0)))),
        F::Erfc => Ok(Value::Double(libm::erfc(x(0)))),
        F::Gamma | F::Lgamma => gamma(f, x(0)).map(Value::Double),
        F::ColumnSize => {
            let mut bytes = Vec::new();
            super::codec::put_value(&mut bytes, &v[0]);
            Ok(count(bytes.len()))
        }
        F::NameWithOid => match v[1] {
            Value::Oid(oid) => Ok(Value::Text(super::system::name_with_oid(s(0), oid))),
            _ => Err(Error::Corruption("nameconcatoid without a number".into())),
        },
        F::Transaction { .. } => unreachable!("computed by func::eval_call"),
        F::Atan2d => Ok(Value::Double(x(0).atan2(x(1)) / 1f64.atan() * 45.0)),
        F::Translate => {
            let (from, to): (Vec<char>, Vec<char>) = (s(1).chars().collect(), s(2).chars().collect());
            text(s(0).chars().filter_map(|c| from.iter().position(|f| *f == c).map_or(Some(c), |i| to.get(i).copied())).collect())
        }
        F::QuoteIdent => text(parser::quote_ident_strict(s(0))),
        F::QuoteLiteral | F::QuoteNullable => text(format::quote_literal(s(0))),
        F::Unistr => unistr(s(0)).map(Value::Text),
        F::Normalize => normalize(s(0), v.get(1).map_or("NFC", |_| s(1))).map(Value::Text),
        F::IsNormalized => Ok(Value::Boolean(normalize(s(0), v.get(1).map_or("NFC", |_| s(1)))? == s(0))),
        // jak małe litery: PostgreSQL z naszym domyślnym sortowaniem (`C.UTF-8`) robi to samo
        F::Casefold => text(s(0).to_lowercase()),
        F::ParseIdent => {
            let parts = parse_ident(s(0), v.get(1) != Some(&Value::Boolean(false)))?;
            Ok(Value::Array(Box::new(super::array::Array::new(TXT, parts.into_iter().map(Value::Text).collect()))))
        }
        F::Length => Ok(count(bytes(0).len())),
        F::Sha224 | F::Sha256 | F::Sha384 | F::Sha512 => {
            use sha2::Digest;
            Ok(Value::Bytea(match f {
                F::Sha224 => sha2::Sha224::digest(bytes(0)).to_vec(),
                F::Sha256 => sha2::Sha256::digest(bytes(0)).to_vec(),
                F::Sha384 => sha2::Sha384::digest(bytes(0)).to_vec(),
                _ => sha2::Sha512::digest(bytes(0)).to_vec(),
            }))
        }
        F::Crc32 => Ok(Value::BigInt(crc32(bytes(0)).into())),
        F::Crc32c => Ok(Value::BigInt(crc32c::crc32c(bytes(0)).into())),
        F::BitCount => Ok(Value::BigInt(bytes(0).iter().map(|b| i64::from(b.count_ones())).sum())),
        F::GetByte => Ok(Value::Integer(bytes(0)[index(int(1), bytes(0).len())?].into())),
        F::SetByte => {
            let i = index(int(1), bytes(0).len())?;
            let mut b = bytes(0).to_vec();
            b[i] = int(2) as u8;
            Ok(Value::Bytea(b))
        }
        F::GetBit => {
            // bity od najmłodszego w każdym bajcie, inaczej niż w typie `bit`
            let i = index(int(1), bytes(0).len() * 8)?;
            Ok(Value::Integer((bytes(0)[i / 8] >> (i % 8) & 1).into()))
        }
        F::SetBit => {
            let i = index(int(1), bytes(0).len() * 8)?;
            if !(0..=1).contains(&int(2)) {
                return Err(sql_err("22023", "new bit must be 0 or 1"));
            }
            let mut b = bytes(0).to_vec();
            b[i / 8] = b[i / 8] & !(1 << (i % 8)) | (int(2) as u8) << (i % 8);
            Ok(Value::Bytea(b))
        }
        F::Btrim | F::Ltrim | F::Rtrim => {
            let mut b = bytes(0);
            while f != F::Rtrim && b.first().is_some_and(|c| bytes(1).contains(c)) {
                b = &b[1..];
            }
            while f != F::Ltrim && b.last().is_some_and(|c| bytes(1).contains(c)) {
                b = &b[..b.len() - 1];
            }
            Ok(Value::Bytea(b.to_vec()))
        }
        F::Substring => Ok(Value::Bytea(part(bytes(0), int(1), v.get(2).map(|_| int(2)))?.to_vec())),
        F::Position => {
            let (all, sub) = (bytes(0), bytes(1));
            let at = if sub.is_empty() { Some(0) } else { all.windows(sub.len()).position(|w| w == sub) };
            Ok(count(at.map_or(0, |i| i + 1)))
        }
        F::Overlay => {
            let len = v.get(3).map_or(bytes(1).len() as i64, |_| int(3));
            if int(2) <= 0 {
                return Err(negative_length());
            }
            let mut b = part(bytes(0), 1, Some(int(2) - 1))?.to_vec();
            b.extend_from_slice(bytes(1));
            b.extend_from_slice(part(bytes(0), int(2).saturating_add(len), None)?);
            Ok(Value::Bytea(b))
        }
        F::Reverse => Ok(Value::Bytea(bytes(0).iter().rev().copied().collect())),
        F::ConvertTo => {
            only_utf8(s(1), "destination")?;
            Ok(Value::Bytea(s(0).as_bytes().to_vec()))
        }
        F::ConvertFrom => {
            only_utf8(s(1), "source")?;
            let bad = |at: usize| {
                let shown: Vec<String> = bytes(0)[at..].iter().take(1).map(|b| format!("0x{b:02x}")).collect();
                sql_err("22021", format!("invalid byte sequence for encoding \"UTF8\": {}", shown.join(" ")))
            };
            match std::str::from_utf8(bytes(0)) {
                Ok(t) => t.find('\0').map_or_else(|| text(t.to_string()), |i| Err(bad(i))),
                Err(e) => Err(bad(e.valid_up_to())),
            }
        }
        F::Encoding => text("UTF8".into()),
        F::NotifyUsage => Ok(Value::Double(0.0)),
        F::MakeDate => Ok(Value::Date(datetime::check_date(day(int(0), int(1), int(2))?)?)),
        F::MakeTime => time(int(0), int(1), x(2)).map(Value::Time),
        F::MakeTimestamp => Ok(Value::Timestamp(clock(v)?)),
        F::MakeTimestamptz => {
            let local = clock(v)?;
            let utc = match v.get(6) {
                None => zone::to_utc(local),
                Some(_) => zone_of(s(6))?.to_utc(local),
            };
            Ok(Value::Timestamptz(datetime::check_timestamp(utc)?))
        }
        F::DateBin => date_bin(v),
        F::ClockTimestamp => Ok(Value::Timestamptz(super::now())),
        F::TimeOfDay => time_of_day(super::now()).map(Value::Text),
        F::IsFinite => Ok(Value::Boolean(match &v[0] {
            Value::Interval(i) => i.is_finite(),
            v => v.as_moment().is_none_or(datetime::is_finite),
        })),
        F::UuidSend => {
            let Value::Uuid(u) = &v[0] else { return Ok(Value::Null) };
            Ok(Value::Bytea(u.to_vec()))
        }
        F::UuidVersion | F::UuidTimestamp => {
            let Value::Uuid(u) = &v[0] else { return Ok(Value::Null) };
            if u[8] >> 6 != 0b10 {
                return Ok(Value::Null); // inny wariant niż RFC 9562
            }
            let version = u[6] >> 4;
            if f == F::UuidVersion {
                return Ok(Value::SmallInt(version.into()));
            }
            Ok(match version {
                1 => {
                    let ticks = i64::from(u[6] & 15) << 56 | i64::from(u[7]) << 48 | i64::from(u[4]) << 40 | i64::from(u[5]) << 32
                        | i64::from(u32::from_be_bytes([u[0], u[1], u[2], u[3]]));
                    // setki nanosekund od 15 października 1582
                    Value::Timestamptz(ticks / 10 - 12_219_292_800_000_000)
                }
                7 => Value::Timestamptz(u[..6].iter().fold(0, |n, b| n << 8 | i64::from(*b)) * 1000),
                _ => Value::Null,
            })
        }
        F::Sleep => sleep(x(0)).and_then(|()| done()),
        F::SleepFor => {
            let Value::Interval(i) = &v[0] else { return done() };
            let now = super::now();
            sleep(interval::add_in_zone(now, i, &zone::session().unwrap_or(Zone::Fixed(0)))?.saturating_sub(now) as f64 / 1e6).and_then(|()| done())
        }
        F::SleepUntil => sleep(v[0].as_moment().unwrap_or_default().saturating_sub(super::now()) as f64 / 1e6).and_then(|()| done()),
        F::CountNulls(_) | F::Overlaps | F::SetConfig | F::Notify | F::Channels => unreachable!("handled above"),
    }
}

fn count(n: usize) -> Value {
    Value::Integer(i32::try_from(n).unwrap_or(i32::MAX))
}

// ---------------------------------------------------------------- liczby

fn exact(v: &Value) -> &Numeric {
    static ZERO: OnceLock<Numeric> = OnceLock::new();
    if let Value::Numeric(n) = v { n } else { ZERO.get_or_init(Numeric::default) }
}

fn exact2(v: &[Value]) -> (&Numeric, &Numeric) {
    (exact(&v[0]), exact(&v[1]))
}

fn fit_int(n: i128, small: bool) -> Result<Value> {
    if small {
        return i32::try_from(n).map(Value::Integer).map_err(|_| sql_err("22003", "integer out of range"));
    }
    i64::try_from(n).map(Value::BigInt).map_err(|_| sql_err("22003", "bigint out of range"))
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Wynik ma tyle miejsc po przecinku, ile dokładniejszy z argumentów.
fn gcd_exact(a: &Numeric, b: &Numeric) -> Result<Numeric> {
    if a.is_special() || b.is_special() {
        return Ok(Numeric::nan());
    }
    let scale = a.scale().max(b.scale());
    let (mut a, mut b) = (a.clone().abs(), b.clone().abs());
    while let Some(r) = a.rem(&b) {
        interrupt::check()?;
        (a, b) = (b, r?);
    }
    a.round(scale)
}

fn lcm_exact(a: &Numeric, b: &Numeric) -> Result<Numeric> {
    if a.is_special() || b.is_special() {
        return Ok(Numeric::nan());
    }
    let scale = a.scale().max(b.scale());
    if a.is_zero() || b.is_zero() {
        return Numeric::default().round(scale);
    }
    let times = a.div(&gcd_exact(a, b)?).unwrap_or_else(|| Ok(Numeric::default()))?.round(0)?;
    times.mul(b)?.abs().round(scale)
}

fn factorial(n: i64) -> Result<Numeric> {
    if n < 0 {
        return Err(sql_err("22003", "factorial of a negative number is undefined"));
    }
    if n > 32_177 {
        return Err(sql_err("22003", "value overflows numeric format"));
    }
    let mut out = Numeric::from(1i64);
    let mut n = n;
    while n > 1 {
        interrupt::check()?;
        // kilka czynników naraz: mniej mnożeń długich liczb
        let mut part = 1i64;
        while n > 1 && let Some(p) = part.checked_mul(n) {
            part = p;
            n -= 1;
        }
        out = out.mul(&part.into())?;
    }
    Ok(out)
}

fn min_scale(n: &Numeric) -> usize {
    n.to_string().split_once('.').map_or(0, |(_, frac)| frac.trim_end_matches('0').len())
}

fn random_bits() -> Result<u64> {
    super::func::random_u64()
}

/// Liczba całkowita z przedziału `0..=range`, każda równie prawdopodobna.
fn random_below(range: u64) -> Result<u64> {
    if range == 0 {
        return Ok(0);
    }
    loop {
        let n = random_bits()? >> range.leading_zeros();
        if n <= range {
            return Ok(n);
        }
    }
}

fn random_range(low: &Value, high: &Value) -> Result<Value> {
    let bounds = || sql_err("22023", "lower bound must be less than or equal to upper bound");
    if let (Value::Numeric(a), Value::Numeric(b)) = (low, high) {
        for (n, which) in [(a, "lower"), (b, "upper")] {
            if n.is_special() {
                return Err(sql_err("22023", format!("{which} bound cannot be {}", if n.is_nan() { "NaN" } else { "infinity" })));
            }
        }
        let scale = a.scale().max(b.scale());
        let range = b.sub(a)?;
        if range.is_negative() {
            return Err(bounds());
        }
        let digits = range.round(scale)?.to_string().replace('.', "");
        let limit = digits.trim_start_matches('0');
        let picked = loop {
            interrupt::check()?;
            let mut text = String::with_capacity(limit.len());
            while text.len() < limit.len() {
                text += &format!("{:018}", random_below(999_999_999_999_999_999)?);
            }
            text.truncate(limit.len());
            if *text <= *limit {
                break text;
            }
        };
        let picked = format!("{picked:0>width$}", width = scale + 1);
        let (int, frac) = picked.split_at(picked.len() - scale);
        let picked: Numeric = if scale == 0 { int.parse()? } else { format!("{int}.{frac}").parse()? };
        return Ok(Value::Numeric(a.add(&picked)?));
    }
    let of = |v: &Value| match v {
        Value::Date(d) => i64::from(*d),
        v => v.as_i64().or_else(|| v.as_moment()).unwrap_or_default(),
    };
    let (a, b) = (of(low), of(high));
    if [low, high].iter().any(|v| v.as_moment().is_some_and(|us| !datetime::is_finite(us))) {
        return Err(sql_err("22023", "lower and upper bounds must be finite"));
    }
    if a > b {
        return Err(bounds());
    }
    let n = a.wrapping_add(random_below(b.wrapping_sub(a) as u64)? as i64);
    Ok(match low {
        Value::Integer(_) => Value::Integer(n as i32),
        Value::Date(_) => Value::Date(n as i32),
        Value::Timestamp(_) => Value::Timestamp(n),
        Value::Timestamptz(_) => Value::Timestamptz(n),
        _ => Value::BigInt(n),
    })
}

/// Funkcje w stopniach liczone jak w PostgreSQL, żeby okrągłe kąty dawały okrągłe wyniki (`sind(30)` = 0.5).
/// Bieguny (zero i ujemne liczby całkowite) są przepełnieniem, jak w PostgreSQL.
fn gamma(f: F, x: f64) -> Result<f64> {
    let overflow = || sql_err("22003", "value out of range: overflow");
    if x.is_nan() {
        return Ok(x);
    }
    if f == F::Lgamma {
        let r = libm::lgamma(x);
        return if r.is_infinite() && x.is_finite() { Err(overflow()) } else { Ok(r) };
    }
    let r = libm::tgamma(x);
    match r {
        _ if x == f64::INFINITY => Ok(x),
        _ if r.is_infinite() || r.is_nan() => Err(overflow()),
        0.0 => Err(sql_err("22003", "value out of range: underflow")),
        _ => Ok(r),
    }
}

fn trig(f: F, x: f64) -> Result<f64> {
    const RAD: f64 = 0.017_453_292_519_943_295;
    let sin30 = |x: f64| (x * RAD).sin() / (30.0 * RAD).sin() / 2.0;
    let cos60 = |x: f64| 1.0 - (1.0 - (x * RAD).cos()) / (1.0 - (60.0 * RAD).cos()) / 2.0;
    let sin_quarter = |x: f64| if x <= 30.0 { sin30(x) } else { cos60(90.0 - x) };
    let cos_quarter = |x: f64| if x <= 60.0 { cos60(x) } else { sin30(90.0 - x) };
    let asin_half = |x: f64| x.asin() / 0.5f64.asin() * 30.0;
    let acos_half = |x: f64| x.acos() / 0.5f64.acos() * 60.0;
    let asin_quarter = |x: f64| if x <= 0.5 { asin_half(x) } else { 90.0 - acos_half(x) };
    let acos_quarter = |x: f64| if x <= 0.5 { 90.0 - asin_half(x) } else { acos_half(x) };
    let range = || sql_err("22003", "input is out of range");
    if x.is_nan() {
        return Ok(x);
    }
    let finite = |r: f64| if r.is_infinite() && x.is_finite() { Err(sql_err("22003", "value out of range: overflow")) } else { Ok(r) };
    match f {
        F::Sinh => finite(x.sinh()).or(Ok(f64::INFINITY.copysign(x))),
        F::Cosh => finite(x.cosh()).or(Ok(f64::INFINITY)),
        F::Tanh => Ok(x.tanh()),
        F::Asinh => Ok(x.asinh()),
        F::Acosh => if x < 1.0 { Err(range()) } else { Ok(x.acosh()) },
        F::Atanh => if x.abs() > 1.0 { Err(range()) } else { Ok(x.atanh()) },
        F::Cot => if x.is_infinite() { Err(range()) } else { Ok(1.0 / x.tan()) },
        F::Sind | F::Cosd | F::Tand | F::Cotd => {
            if x.is_infinite() {
                return Err(range());
            }
            // sprowadzenie do pierwszej ćwiartki; `flip` = zmiana znaku
            let mut a = x % 360.0;
            let mut sign = 1.0;
            if a < 0.0 {
                a = -a;
                if f != F::Cosd { sign = -sign }
            }
            if a > 180.0 {
                a = 360.0 - a;
                if f != F::Cosd { sign = -sign }
            }
            if a > 90.0 {
                a = 180.0 - a;
                if f != F::Sind { sign = -sign }
            }
            Ok(match f {
                F::Sind => sign * sin_quarter(a),
                F::Cosd => sign * cos_quarter(a),
                F::Tand => sign * (sin_quarter(a) / cos_quarter(a) / (sin_quarter(45.0) / cos_quarter(45.0))) + 0.0,
                _ => sign * (cos_quarter(a) / sin_quarter(a) / (cos_quarter(45.0) / sin_quarter(45.0))) + 0.0,
            })
        }
        F::Asind | F::Acosd if x.abs() > 1.0 => Err(range()),
        F::Asind => Ok(if x >= 0.0 { asin_quarter(x) } else { -asin_quarter(-x) }),
        F::Acosd => Ok(if x >= 0.0 { acos_quarter(x) } else { 90.0 + asin_quarter(-x) }),
        _ => Ok(x.atan() / 1f64.atan() * 45.0),
    }
}

// ---------------------------------------------------------------- tekst i bajty

fn index(n: i64, len: usize) -> Result<usize> {
    usize::try_from(n).ok().filter(|i| *i < len).ok_or_else(|| sql_err("2202E", format!("index {n} out of valid range, 0..{}", len as i64 - 1)))
}

fn negative_length() -> Error {
    sql_err("22011", "negative substring length not allowed")
}

/// `substring` na bajtach: miejsce od 1, a część przed początkiem tylko skraca wynik.
fn part(b: &[u8], from: i64, len: Option<i64>) -> Result<&[u8]> {
    let end = match len {
        Some(n) if n < 0 => return Err(negative_length()),
        Some(n) => from.saturating_add(n),
        None => i64::MAX,
    };
    let at = |n: i64| usize::try_from(n - 1).unwrap_or(0).min(b.len());
    Ok(&b[at(from.max(1))..at(end.max(1))])
}

fn only_utf8(name: &str, what: &str) -> Result<()> {
    let plain: String = name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_lowercase();
    match plain.as_str() {
        "utf8" | "unicode" => Ok(()),
        "sqlascii" | "latin1" | "latin2" | "iso88591" | "iso88592" | "win1250" | "win1252" => {
            Err(sql_err("0A000", format!("encoding \"{name}\" is not supported, only UTF8 is")))
        }
        _ => Err(sql_err("22023", format!("invalid {what} encoding name \"{name}\""))),
    }
}

/// CRC-32 znane z ZIP i PNG (`crc32c` to inny wielomian).
fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !data.iter().fold(!0, |c, b| TABLE[((c ^ u32::from(*b)) & 255) as usize] ^ c >> 8)
}

fn normalize(s: &str, form: &str) -> Result<String> {
    use icu_normalizer::{ComposingNormalizerBorrowed as Composing, DecomposingNormalizerBorrowed as Decomposing};
    if s.is_ascii() && matches!(form.to_uppercase().as_str(), "NFC" | "NFD" | "NFKC" | "NFKD") {
        return Ok(s.to_string());
    }
    Ok(match form.to_uppercase().as_str() {
        "NFC" => Composing::new_nfc().normalize(s),
        "NFKC" => Composing::new_nfkc().normalize(s),
        "NFD" => Decomposing::new_nfd().normalize(s),
        "NFKD" => Decomposing::new_nfkd().normalize(s),
        _ => return Err(sql_err("22023", format!("invalid normalization form: {form}"))),
    }
    .into_owned())
}

/// `\XXXX`, `\+XXXXXX`, `\uXXXX`, `\UXXXXXXXX` i `\\`.
fn unistr(s: &str) -> Result<String> {
    let bad = || {
        sql_err("42601", "invalid Unicode escape").with_hint("Unicode escapes must be \\XXXX, \\+XXXXXX, \\uXXXX, or \\UXXXXXXXX.")
    };
    let pair = || sql_err("42601", "invalid Unicode surrogate pair");
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let mut high = None;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c != '\\' {
            if high.is_some() {
                return Err(pair());
            }
            out.push(c);
            continue;
        }
        if let Some(tail) = rest.strip_prefix('\\') {
            if high.is_some() {
                return Err(pair());
            }
            out.push('\\');
            rest = tail;
            continue;
        }
        let (skip, digits) = match rest.as_bytes().first() {
            Some(b'+') => (1, 6),
            Some(b'u') => (1, 4),
            Some(b'U') => (1, 8),
            _ => (0, 4),
        };
        let hex = rest.get(skip..skip + digits).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(bad)?;
        let code = u32::from_str_radix(hex, 16).map_err(|_| bad())?;
        rest = &rest[skip + digits..];
        let code = match (high.take(), code) {
            (None, 0xD800..=0xDBFF) => {
                high = Some(code);
                continue;
            }
            (Some(h), 0xDC00..=0xDFFF) => 0x10000 + ((h - 0xD800) << 10) + (code - 0xDC00),
            (Some(_), _) | (None, 0xDC00..=0xDFFF) => return Err(pair()),
            (None, c) => c,
        };
        let c = char::from_u32(code).filter(|c| *c != '\0').ok_or_else(|| sql_err("22023", format!("invalid Unicode code point: {code:04X}")))?;
        out.push(c);
    }
    if high.is_some() { Err(pair()) } else { Ok(out) }
}

/// Dzieli `schemat.tabela` na części; nazwy bez cudzysłowu zamienia na małe litery. `strict` = za nazwą nie może być nic więcej.
fn parse_ident(s: &str, strict: bool) -> Result<Vec<String>> {
    let bad = |detail: Option<&str>| {
        let e = sql_err("22023", format!("string is not a valid identifier: \"{s}\""));
        match detail {
            Some(d) => e.with_detail(d),
            None => e,
        }
    };
    let space = |c: char| c.is_ascii_whitespace() || c == '\x0b';
    let mut out = Vec::new();
    let mut rest = s.trim_start_matches(space);
    let mut after_dot = false;
    loop {
        let first = rest.chars().next();
        if first == Some('"') {
            let mut name = String::new();
            rest = &rest[1..];
            loop {
                let end = rest.find('"').ok_or_else(|| bad(Some("String has unclosed double quotes.")))?;
                name += &rest[..end];
                rest = &rest[end + 1..];
                let Some(tail) = rest.strip_prefix('"') else { break };
                name.push('"');
                rest = tail;
            }
            if name.is_empty() {
                return Err(bad(Some("Quoted identifier must not be empty.")));
            }
            out.push(name);
        } else if first.is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()) {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii())).unwrap_or(rest.len());
            out.push(rest[..end].to_ascii_lowercase());
            rest = &rest[end..];
        } else {
            return Err(bad(if first == Some('.') {
                Some("No valid identifier before \".\".")
            } else if after_dot {
                Some("No valid identifier after \".\".")
            } else {
                None
            }));
        }
        rest = rest.trim_start_matches(space);
        match rest.strip_prefix('.') {
            Some(tail) => {
                after_dot = true;
                rest = tail.trim_start_matches(space);
            }
            None if rest.is_empty() || !strict => return Ok(out),
            None => return Err(bad(None)),
        }
    }
}

// ---------------------------------------------------------------- daty

fn day(year: i64, month: i64, day: i64) -> Result<i64> {
    // rok ujemny (p.n.e.) byłby poza zakresem naszych dat
    if year == 0 || !(1..=12).contains(&month) || day < 1 || year > 0 && day > interval::days_in_month(year, month) {
        return Err(sql_err("22008", format!("date field value out of range: {year}-{month:02}-{day:02}")));
    }
    Ok(datetime::days_from_civil(if year < 0 { year + 1 } else { year }, month, day))
}

fn time(hour: i64, minute: i64, second: f64) -> Result<i64> {
    let in_range = (0..=24).contains(&hour) && (0..60).contains(&minute) && (0.0..=60.0).contains(&second);
    if !in_range || hour == 24 && (minute > 0 || second > 0.0) {
        let shown = if second.is_nan() { "NaN".into() } else { format!("{second:0>2}") };
        return Err(sql_err("22008", format!("time field value out of range: {hour}:{minute:02}:{shown}")));
    }
    Ok((hour * 60 + minute) * 60_000_000 + (second * 1e6).round_ties_even() as i64)
}

/// Rok, miesiąc, dzień, godzina, minuta, sekunda → czas na zegarze.
fn clock(v: &[Value]) -> Result<i64> {
    let n = |i: usize| v[i].as_i64().unwrap_or_default();
    let days = day(n(0), n(1), n(2))?;
    let time = time(n(3), n(4), v[5].as_f64().unwrap_or_default())?;
    datetime::check_timestamp(i64::from(datetime::check_date(days)?) * DAY + time)
}

/// Strefa w `make_timestamptz`: `+02:00` liczy się na wschód (inaczej niż w zapisie POSIX), reszta to nazwa.
fn zone_of(name: &str) -> Result<Zone> {
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(sql_err("22023", format!("invalid input syntax for type numeric time zone: \"{name}\""))
            .with_hint("Numeric time zones must have \"-\" or \"+\" as first character."));
    }
    let Some(digits) = name.strip_prefix(['+', '-']) else { return Zone::find(name) };
    let parts: Option<Vec<i64>> = match digits.len() {
        3 | 4 if !digits.contains(':') => {
            digits.split_at_checked(digits.len() - 2).and_then(|(h, m)| [h, m].iter().map(|p| p.parse().ok()).collect())
        }
        _ => digits.split(':').map(|p| p.parse().ok().filter(|_| p.len() <= 2)).collect(),
    };
    let Some(parts) = parts.filter(|p| p.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit() || b == b':')) else {
        return Zone::find(name);
    };
    let at = |i: usize| parts.get(i).copied().unwrap_or(0);
    if at(0) > 15 || at(1) > 59 || at(2) > 59 {
        return Err(sql_err("22023", format!("numeric time zone \"{name}\" out of range")));
    }
    let seconds = at(0) * 3600 + at(1) * 60 + at(2);
    Ok(Zone::Fixed(interval::SECOND * if name.starts_with('-') { -seconds } else { seconds }))
}

fn date_bin(v: &[Value]) -> Result<Value> {
    let Value::Interval(stride) = &v[0] else { return Ok(Value::Null) };
    let (at, origin) = (v[1].as_moment().unwrap_or_default(), v[2].as_moment().unwrap_or_default());
    if !datetime::is_finite(at) {
        return Ok(v[1].clone());
    }
    if !datetime::is_finite(origin) {
        return Err(sql_err("22008", "origin out of range"));
    }
    if !stride.is_finite() {
        return Err(sql_err("22008", "timestamps cannot be binned into infinite intervals"));
    }
    if stride.months() != 0 {
        return Err(sql_err("0A000", "timestamps cannot be binned into intervals containing months or years"));
    }
    let out_of_range = || sql_err("22008", "interval out of range");
    let stride = i64::from(stride.days()).checked_mul(DAY).and_then(|d| d.checked_add(stride.micros())).ok_or_else(out_of_range)?;
    if stride <= 0 {
        return Err(sql_err("22008", "stride must be greater than zero"));
    }
    let bin = at.checked_sub(origin).and_then(|d| d.div_euclid(stride).checked_mul(stride)).and_then(|b| b.checked_add(origin));
    let us = datetime::check_timestamp(bin.ok_or_else(out_of_range)?)?;
    Ok(if matches!(v[1], Value::Timestamptz(_)) { Value::Timestamptz(us) } else { Value::Timestamp(us) })
}

/// Np. `Wed Dec 23 14:05:06.123456 2026 UTC`.
fn time_of_day(now: i64) -> Result<String> {
    let clock = format::moment::to_char_moment(&Value::Timestamptz(now), "Dy Mon DD HH24:MI:SS.US YYYY")?;
    Ok(format!("{clock} {}", zone::session_offset(now).1))
}

/// `(początek, koniec) OVERLAPS (początek, koniec)`; koniec może być długością. Przedziały są półotwarte, ale pusty
/// liczy się jako chwila. Znany koniec czasem wystarcza do odpowiedzi mimo NULL-a, tak samo jak w PostgreSQL.
fn overlaps(v: &[Value]) -> Result<Value> {
    let at = |v: &Value| match v {
        Value::Time(t) => Some(*t),
        // jedna liczba w kolejności `timetz`: chwila doby w UTC, potem strefa
        Value::TimeTz(t) => {
            let (utc, west) = t.order();
            Some((utc << 18) + i64::from(west))
        }
        v => v.as_moment(),
    };
    let period = |start: &Value, end: &Value| -> Result<Option<(i64, Option<i64>)>> {
        let from = at(start);
        let to = match (end, start) {
            (Value::Interval(i), Value::Time(t)) => Some(interval::add_to_time(*t, i, false)?),
            (Value::Interval(i), Value::Timestamp(t)) => Some(interval::add_to_timestamp(*t, i)?),
            (Value::Interval(i), Value::Timestamptz(t)) => Some(match zone::session() {
                Some(z) => interval::add_in_zone(*t, i, &z)?,
                None => interval::add_to_timestamp(*t, i)?,
            }),
            (Value::Interval(_), _) => None,
            (e, _) => at(e),
        };
        Ok(match (from, to) {
            (Some(a), Some(b)) => Some((a.min(b), Some(a.max(b)))),
            (Some(a), None) | (None, Some(a)) => Some((a, None)),
            (None, None) => None,
        })
    };
    let (Some(a), Some(b)) = (period(&v[0], &v[1])?, period(&v[2], &v[3])?) else { return Ok(Value::Null) };
    // `first` zaczyna się wcześniej, więc liczy się tylko jego koniec
    let (first, second) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    let answer = if a.0 == b.0 {
        (a.1.is_some() && b.1.is_some()).then_some(true)
    } else {
        match first.1 {
            None => None,
            Some(end) if second.0 < end => Some(true),
            Some(_) => second.1.map(|_| false),
        }
    };
    Ok(answer.map_or(Value::Null, Value::Boolean))
}

fn sleep(seconds: f64) -> Result<()> {
    let limit = std::time::Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(std::time::Duration::MAX);
    let start = crate::sync::now();
    loop {
        interrupt::check_interrupt()?;
        let left = limit.saturating_sub(crate::sync::now().saturating_duration_since(start));
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(std::time::Duration::from_millis(10)));
    }
}

/// Krok agregatów `bit_and`, `bit_or` i `bit_xor`.
pub fn bitwise(op: BinOp, a: &Value, b: &Value) -> Result<Value> {
    let f = |a: i64, b: i64| match op {
        BinOp::BitAnd => a & b,
        BinOp::BitOr => a | b,
        _ => a ^ b,
    };
    Ok(match (a, b) {
        (Value::SmallInt(a), Value::SmallInt(b)) => Value::SmallInt(f((*a).into(), (*b).into()) as i16),
        (Value::Integer(a), Value::Integer(b)) => Value::Integer(f((*a).into(), (*b).into()) as i32),
        (Value::BigInt(a), Value::BigInt(b)) => Value::BigInt(f(*a, *b)),
        (Value::Bit(a), Value::Bit(b)) => Value::Bit(match op {
            BinOp::BitAnd => a.and(b)?,
            BinOp::BitOr => a.or(b)?,
            _ => a.xor(b)?,
        }),
        _ => a.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::interval::Interval;

    /// Opis i liczenie muszą do siebie pasować: każda funkcja przyjmuje swoje typy bez paniki, także przy wartościach skrajnych.
    #[test]
    fn every_variant_takes_its_own_types() {
        let samples = |t: DataType| -> Vec<Value> {
            match t {
                DataType::Integer => vec![Value::Integer(0), Value::Integer(i32::MIN), Value::Integer(i32::MAX), Value::Integer(3)],
                DataType::BigInt => vec![Value::BigInt(0), Value::BigInt(i64::MIN), Value::BigInt(i64::MAX), Value::BigInt(3)],
                DataType::Numeric(_) => ["0", "-7.250", "1e40", "3"].iter().map(|s| Value::Numeric(s.parse().unwrap())).collect(),
                DataType::Double => [0.0, -1.5, 1e308, f64::NAN, f64::INFINITY].map(Value::Double).to_vec(),
                DataType::Text => ["", "ą\"b.c", "\\00", "UTC"].map(|s| Value::Text(s.into())).to_vec(),
                DataType::Bytea => vec![Value::Bytea(vec![]), Value::Bytea(vec![0, 255, 7])],
                DataType::Boolean => vec![Value::Boolean(false)],
                DataType::Date => vec![Value::Date(datetime::MIN_DATE), Value::Date(datetime::MAX_DATE)],
                DataType::Time(_) => vec![Value::Time(0), Value::Time(DAY - 1)],
                DataType::Timestamp(_) => vec![Value::Timestamp(i64::from(datetime::MIN_DATE) * DAY), Value::Timestamp(i64::from(datetime::MAX_DATE) * DAY)],
                DataType::Timestamptz(_) => vec![Value::Timestamptz(i64::from(datetime::MIN_DATE) * DAY), Value::Timestamptz(i64::from(datetime::MAX_DATE) * DAY)],
                DataType::Interval(..) => vec![Value::Interval(Interval::new(0, 0, 1)), Value::Interval(Interval::new(i32::MAX, i32::MAX, i64::MAX))],
                DataType::TimeTz(_) => vec![Value::TimeTz(datetime::TimeTz { time: DAY, offset: -64_800 }), Value::TimeTz(datetime::TimeTz { time: 0, offset: 64_800 })],
                DataType::Inet => ["0.0.0.0/0", "255.255.255.255", "::/0", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff/127"].map(|s| Value::Inet(super::net::Inet::parse(s, false).unwrap())).to_vec(),
                DataType::Cidr => vec![Value::Inet(super::net::Inet::parse("10.1/16", true).unwrap())],
                DataType::MacAddr => vec![Value::Mac(mac::Mac::new([0xff; 6]))],
                DataType::Geo(k) => geofn::samples(k),
                DataType::MacAddr8 => vec![Value::Mac(mac::Mac::new8([0x80; 8]))],
                DataType::Money => vec![Value::Money(money::Money(i64::MIN)), Value::Money(money::Money(i64::MAX)), Value::Money(money::Money(101))],
                DataType::Oid => vec![Value::Oid(0), Value::Oid(u32::MAX)],
                DataType::Uuid => vec![Value::Uuid([0xff; 16]), Value::Uuid([0x97; 16])],
                DataType::Xml => ["<a>x</a>", "text", ""].map(|s| Value::Xml(super::super::xml::Xml::trusted(s.into()))).to_vec(),
                t if t == TXTS => vec![Value::from(Array::new(DataType::Text, vec![])), Value::from(Array::new(DataType::Text, vec![Value::Null, Value::Text("p".into())]))],
                t => panic!("no sample for {t:?}"),
            }
        };
        for &(_, args, _, f) in TABLE.iter().filter(|r| !r.0.starts_with("pg_sleep") && !matches!(r.3, F::Transaction { .. })) {
            for k in 0..20 {
                let pick = |(i, t): (usize, &DataType)| {
                    let s = samples(*t);
                    s[(k * (i + 1) + k / 3) % s.len()].clone()
                };
                let v: Vec<Value> = args.iter().enumerate().map(pick).collect();
                let _ = eval(f, &v);
                let _ = eval(f, &vec![Value::Null; args.len()]);
            }
        }
    }

    #[test]
    fn known_checksums() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32c::crc32c(b"123456789"), 0xE306_9283);
    }
}
