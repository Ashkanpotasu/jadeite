-- NATURAL JOIN (0.6.0, krok 18d). Wyniki liczy zadanie CI `postgres`.
-- Wspólne kolumny id,name; dopasowanie tylko (1,'a').
count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL JOIN (VALUES (1,'a'),(2,'x')) b(id,name)
count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL INNER JOIN (VALUES (1,'a'),(2,'x')) b(id,name)
count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL LEFT JOIN (VALUES (1,'a'),(2,'x')) b(id,name)
count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL RIGHT JOIN (VALUES (1,'a'),(2,'x')) b(id,name)
count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL FULL JOIN (VALUES (1,'a'),(2,'x')) b(id,name)
-- brak wspólnych kolumn = iloczyn kartezjański
count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL JOIN (VALUES (5,6)) c(x,y)
-- scalona wspólna kolumna w wyniku (pierwsza kolumna pierwszego wiersza)
id FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL JOIN (VALUES (1,'a'),(2,'x')) b(id,name) ORDER BY id
-- jedna wspólna kolumna
count(*) FROM (VALUES (1,10),(2,20)) a(id,x) NATURAL JOIN (VALUES (1,100),(3,300)) b(id,y)
string_agg(x::text, ',' ORDER BY x) FROM (VALUES (1,10),(2,20)) a(id,x) NATURAL JOIN (VALUES (1,100),(3,300)) b(id,y)