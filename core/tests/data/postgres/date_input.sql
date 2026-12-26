-- Daty i czas zapisane inaczej niż w ISO 8601 (0.14.0, 26c).
'January 8, 1999'::date
'8 January 1999'::date
'Jan 8 1999'::date
'8-Jan-1999'::date
'Jan-08-1999'::date
'1999-Jan-08'::date
'08-Jan-99'::date
'Jan-08-99'::date
'99-Jan-08'::date
'1999 Jan 8'::date
'99 Jan 8'::date
'8 Jan 99'::date
'1999 8 Jan'::date
'99 08 Jan'::date
'1/8/1999'::date
'1/18/1999'::date
'18/1/1999'::date
'01/02/03'::date
'1999/1/8'::date
'99-01-08'::date
'08-01-99'::date
'1.8.1999'::date
'1999.01.08'::date
'1999.008'::date
'1999-008'::date
'99008'::date
'19990108'::date
'990108'::date
'1999 008'::date
'J2451187'::date
'J 2451187'::date
'julian 2451187'::date
'J0'::date
'Fri Jan 8 1999'::date
'Friday, January 08, 1999'::date
'Sun Jan 8 1999'::date
'Sept 8 1999'::date
'Janu 8 1999'::date
'January 8, 1999 AD'::date
'January 8, 1999 BC AD'::date
'January 32, 1999'::date
'February 29, 1999'::date
'2/29/2000'::date
'13/13/2024'::date
'1/8'::date
'January 1999'::date
'8 1999'::date
'1999'::date
'69-01-01'::date
'70-01-01'::date
'1/1/69'::date
'1/1/70'::date
'1/1/0'::date
'0000-01-01'::date
'1/1/123'::date
'epoch'::date
'epoch'::timestamp
'epoch'::timestamptz
'EPOCH'::timestamptz
'infinity'::date
'Infinity'::timestamp
' -infinity '::timestamptz
'+infinity'::date
'- infinity'::date
'inf'::date
'invalid'::date
'current'::date
'-infinity 10:00'::timestamp
'epoch 10:00'::timestamp
'today'::date = current_date
'tomorrow'::date = current_date + 1
'yesterday'::date = current_date - 1
'TODAY'::date = current_date
'today'::timestamp = current_date::timestamp
'tomorrow 14:30'::timestamp = current_date + 1 + time '14:30'
'today allballs'::timestamp = current_date::timestamp
'now'::timestamptz = now()
'now'::timestamp = localtimestamp
'now'::date = current_date
'now'::time = localtime
'now'::timetz = current_time
'today'::time
'epoch'::time
'allballs'::time
'allballs'::timetz
'now today'::timestamp
'10:00 today'::timestamp = current_date + time '10:00'
'Jan 8 04:05:06 1999'::timestamp
'Fri Jan 8 04:05:06 1999 PST'::timestamptz
'January 8, 1999 04:05 PM'::timestamp
'1/8/1999 04:05 am'::timestamp
'1/8/1999 12:05 am'::timestamp
'1/8/1999 12:05 pm'::timestamp
'1/8/1999 13:05 pm'::timestamp
'1/8/1999 0:05 pm'::timestamp
'1/8/1999 4 pm'::timestamp
'1999-01-08 040506'::timestamp
'1999-01-08 040506.789'::timestamp
'1999-01-08 0405'::timestamp
'1999-01-08 04'::timestamp
'19990108T040506'::timestamp
'19990108 040506-08'::timestamptz
'1999-01-08T040506Z'::timestamptz
'990108 04:05'::timestamp
'1999-01-08 04:05:06.789-8'::timestamptz
'1999-01-08 04:05:06 -08:00'::timestamptz
'1999-01-08 04:05 +0530'::timestamptz
'1999-01-08 04:05 +5:30:15'::timestamptz
'1999-01-08 04:05 +16'::timestamptz
'1999-01-08 04:05 +1:60'::timestamptz
'1999-01-08 04:05 America/New_York'::timestamptz
'1999-07-08 04:05 america/new_york'::timestamptz
'1999-07-08 04:05 PST8PDT'::timestamptz
'1999-07-08 04:05 EST'::timestamptz
'1999-07-08 04:05 EST DST'::timestamptz
'1999-07-08 04:05 EDT'::timestamptz
'1999-07-08 04:05 UTC'::timestamptz
'1999-07-08 04:05 zulu'::timestamptz
'1999-07-08 04:05 Nowhere/City'::timestamptz
'1999-07-08 04:05 QQQ'::timestamptz
'July 8, 1999 04:05 Europe/Warsaw'::timestamptz
'04:05:06.789'::time
'04:05 PM'::time
'04:05:06 am'::time
'040506'::time
'0405'::time
'040506.5'::time
'12:00 am'::time
'12:00 PM'::time
'T040506'::time
'T04:05'::time
'2003-04-12 04:05:06'::time
'January 8, 1999 04:05'::time
'04:05:06 PST'::timetz
'04:05:06-08:00'::timetz
'04:05 PM +2'::timetz
'040506+0730'::timetz
'2003-04-12 04:05:06 America/New_York'::timetz
'04:05 America/New_York'::timetz
'25:00'::time
'24:00:00'::time
'24:00:01'::time
'23:59:60'::time
'10:60'::time
'05:06.5'::time
'1999-01-08 24:00'::timestamp
'1999-01-08 23:59:60'::timestamp
''::date
'   '::date
'abc'::date
'1999-01-08 x'::date
'1999-01-08 10:00'::date
'1999-01-08 10:00 11:00'::timestamp
'1999-01-08 1999-01-08'::date
'99999-01-01'::date
'at January 8, 1999 on 10:00'::timestamp
'January 8, 1999 (10:00)'::timestamp
('January ' || '8, 1999')::date
'{"January 8, 1999",1/9/1999,infinity}'::date[]
'["Jan 1, 2024","Feb 1, 2024")'::daterange
'[infinity,-infinity]'::daterange
date 'January 8, 1999' + 1
make_date(1999, 1, 8) = 'Jan 8, 1999'
to_date('today', 'YYYY-MM-DD')
-- timezone: America/New_York
'January 8, 1999 04:05 PM'::timestamptz
'today'::timestamptz = date_trunc('day', now())
'now'::timestamp = localtimestamp
'epoch'::timestamptz
'epoch'::timestamp::timestamptz
'July 8, 1999'::timestamptz
'infinity'::timestamptz
'10:00'::timetz IS NOT NULL
