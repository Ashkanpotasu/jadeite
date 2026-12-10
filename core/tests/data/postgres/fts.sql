-- Pełny tekst (8c1). Wyniki: fts.expected (liczy CI na PostgreSQL, patrz README.md).

-- parser: słowa, liczby, wielkość liter, pozycje
to_tsvector('simple', 'The Fat Rats ate the fat cheese')
to_tsvector('simple', '')
to_tsvector('simple', '   ')
to_tsvector('simple', 'Zażółć gęślą jaźń')
to_tsvector('simple', 'ÉCOLE École école')
to_tsvector('simple', 'abc123 123abc a1b2')
to_tsvector('simple', '42 -17 +5 3.14 -2.5 1e10 1.5e-3 .5')
to_tsvector('simple', 'version 1.2.3 and 8.4beta1 v2')
to_tsvector('simple', 'foo-bar baz-qux-quux self-esteem')
to_tsvector('simple', 'naïve-café re-élection')
to_tsvector('simple', 'covid-19 x-1-y 1-2-3 a-1')
to_tsvector('simple', 'mail me at john.doe@example.com or jane@x.org')
to_tsvector('simple', 'http://www.example.com/path/to/page.html?q=1#top')
to_tsvector('simple', 'see https://example.org and ftp://files.example.net/a/b')
to_tsvector('simple', 'host www.postgresql.org:5432 and example.com')
to_tsvector('simple', 'files /usr/local/bin/psql and ~/notes.txt and ./a/b.c')
to_tsvector('simple', 'C:\Windows\system32')
to_tsvector('simple', '<b>bold</b> text <a href="x.html">link</a>')
to_tsvector('simple', '<script>var x = 1;</script> visible <style>p{}</style> also')
to_tsvector('simple', 'Tom &amp; Jerry &#169; &#x41; &nbsp;')
to_tsvector('simple', '<!-- comment --> after')
to_tsvector('simple', 'snake_case and under_score_name')
to_tsvector('simple', 'dots... and commas,,, and semi;colons')
to_tsvector('simple', 'apostrophe''s don''t O''Reilly')
to_tsvector('simple', 'quotes "inside" and (parens) [brackets] {braces}')
to_tsvector('simple', 'emoji 😀 test ✓ check')
to_tsvector('simple', '日本語のテキスト 中文 한국어')
to_tsvector('simple', 'Привет мир, как дела?')
to_tsvector('simple', E'tab\tseparated\twords')
to_tsvector('simple', E'line\nbreak')
to_tsvector('simple', 'repeat repeat repeat repeat')
to_tsvector('simple', 'a b c d e f g h i j k l m n o p q r s t u v w x y z')
to_tsvector('simple', '$100 50% #hashtag @mention')
to_tsvector('simple', 'IPv4 192.168.0.1 and 10.0.0.1:8080')
to_tsvector('simple', '2026-12-09 12:30:45')
to_tsvector('simple', 'x+y=z a*b a/b')
to_tsvector('simple', 'end.')
to_tsvector('simple', '-')
to_tsvector('simple', 'a-')
to_tsvector('simple', '-a')

-- konfiguracje językowe: odmiana i stop-słowa
to_tsvector('english', 'The Fat Rats ate the fat cheese')
to_tsvector('english', 'running runs ran runner easily fairly')
to_tsvector('english', 'a an the of and or but not is are was were be been')
to_tsvector('english', 'generalization generalizations generously')
to_tsvector('english', 'foo-bar self-esteem covid-19')
to_tsvector('english', 'Привет мир')
to_tsvector('english', 'john.doe@example.com http://example.com/x 3.14')
to_tsvector('german', 'Die Häuser und die Bäume wurden größer')
to_tsvector('french', 'Les enfants mangeaient des pommes')
to_tsvector('spanish', 'Los niños corrían rápidamente')
to_tsvector('russian', 'Мы читали интересные книги and reading')
to_tsvector('italian', 'Le ragazze cantavano')
to_tsvector('dutch', 'De kinderen speelden buiten')
to_tsvector('swedish', 'Barnen lekte ute')
to_tsvector('finnish', 'Lapset leikkivät ulkona')
to_tsvector('portuguese', 'As crianças brincavam')
to_tsvector('danish', 'Børnene legede udenfor')
to_tsvector('norwegian', 'Barna lekte ute')
to_tsvector('hungarian', 'A gyerekek játszottak')
to_tsvector('turkish', 'Çocuklar oynuyorlardı')
to_tsvector('romanian', 'Copiii se jucau afară')
to_tsvector('arabic', 'الأطفال يلعبون')
to_tsvector('greek', 'Τα παιδιά έπαιζαν')
to_tsvector('tamil', 'குழந்தைகள் விளையாடினர்')
to_tsvector('polish', 'Dzieci bawiły się')
to_tsvector('polish', 'Niepokojące tajemnice, stopniowe odkrywanie sekretów, rozbudowane teorie przyciągnęły tłumy widzów.')
to_tsvector('polish', 'Kot koty kotami kotów; Kraków, Gdańsk – ulica Długa 15, mieszkanie 7a')
to_tsvector('polish', 'Zażółć gęślą jaźń. Najpiękniejszy, piękniejszy, piękny')
to_tsquery('polish', 'koty & (psami | psów:*)')
to_tsvector('polish', 'Czytałem książki') @@ to_tsquery('polish', 'książka')
plainto_tsquery('polish', 'kot i pies w domu')
to_tsvector('armenian', 'Երեխաները խաղում էին')
to_tsvector('basque', 'Haurrak kanpoan jolasten zeuden')
to_tsvector('catalan', 'Els nens jugaven a fora')
to_tsvector('esperanto', 'La infanoj ludis ekstere')
to_tsvector('estonian', 'Lapsed mängisid õues')
to_tsvector('hindi', 'बच्चे बाहर खेल रहे थे running')
to_tsvector('indonesian', 'Anak-anak bermain di luar')
to_tsvector('irish', 'Bhí na páistí ag imirt amuigh')
to_tsvector('lithuanian', 'Vaikai žaidė lauke')
to_tsvector('nepali', 'केटाकेटीहरू बाहिर खेलिरहेका थिए')
to_tsvector('serbian', 'Деца су се играла напољу')
to_tsvector('yiddish', 'די קינדער האָבן געשפּילט')
to_tsvector('dutch_porter', 'x')
to_tsvector('english', 'skis skiing international internal intern internment interval interfered interferes interference')
to_tsvector('finnish', 'Bodøhön taloihin maahan')
to_tsvector('lithuanian', 'sesers seseris seserimis sesė')
to_tsvector('danish', 'hoppe bygge kommer sidde')
to_tsvector('english'::regconfig, 'cats')
to_tsvector('pg_catalog.english', 'cats')

-- tsvector jako tekst
'a fat cat sat on a mat and ate a fat rat'::tsvector
'a:1 fat:2 cat:3A,4B,5C,6D'::tsvector
'''supernovae stars'':1 sn'::tsvector
'b:2 a:1 b:3 a:1'::tsvector
'a:0'::tsvector
'a:16384'::tsvector
'a:1,1,1'::tsvector
'''with space'' ''quote''''s'' ''back\\slash'''::tsvector
''::tsvector
'a:1A' || 'b:1B c:2'::tsvector
setweight('a:1 b:2,3'::tsvector, 'A')
setweight('a:1 b:2,3'::tsvector, 'C', '{a}')
strip('a:1A b:2,3'::tsvector)
length('a:1 b:2 c'::tsvector)
tsvector_to_array('b:1 a:2'::tsvector)
array_to_tsvector('{c,a,b,a}')
ts_delete('a:1 b:2 c:3'::tsvector, 'b')
ts_filter('a:1A b:2B c:3'::tsvector, '{a,b}')
'a:1 b:2'::tsvector = 'b:2 a:1'::tsvector
'a:1'::tsvector < 'b:1'::tsvector

-- tsquery jako tekst i operatory
'fat & rat'::tsquery
'fat & (rat | cat)'::tsquery
'!fat & !(rat | cat)'::tsquery
'fat <-> rat'::tsquery
'fat <2> rat'::tsquery
'fat:ab & rat:*'::tsquery
'super:*A'::tsquery
'a & b | c & d'::tsquery
'a | b & c'::tsquery
'(a | b) & c'::tsquery
'a <-> (b | c)'::tsquery
'a <-> b <-> c'::tsquery
'!a <-> b'::tsquery
''::tsquery
'&'::tsquery
'a &'::tsquery
'a <0> b'::tsquery
'a <16385> b'::tsquery
'fat'::tsquery && 'rat'::tsquery
'fat'::tsquery || 'rat'::tsquery
!! 'fat'::tsquery
'fat'::tsquery <-> 'rat'::tsquery
tsquery_phrase('fat'::tsquery, 'rat'::tsquery, 10)
numnode('(fat & rat) | cat'::tsquery)
querytree('fat & !rat'::tsquery)
querytree('!rat'::tsquery)

-- zamiana tekstu na zapytanie
to_tsquery('simple', 'Fat & Rats')
to_tsquery('english', 'Fat & Rats:*')
to_tsquery('english', 'the & fat')
to_tsquery('english', 'the')
to_tsquery('english', 'fat <-> the <-> rat')
to_tsquery('english', 'supernovae:A & stars:BC')
to_tsquery('english', 'foo-bar')
to_tsquery('english', '''fat rats''')
to_tsquery('english', 'fat rat')
plainto_tsquery('english', 'The Fat & Rats:C')
plainto_tsquery('english', 'the a an')
phraseto_tsquery('english', 'The Fat Rats')
phraseto_tsquery('english', 'cat in the hat')
phraseto_tsquery('english', 'foo-bar baz')
websearch_to_tsquery('english', 'fat rat')
websearch_to_tsquery('english', '"supernovae stars" -crab')
websearch_to_tsquery('english', 'sad or cat')
websearch_to_tsquery('english', 'signal -"segmentation fault"')
websearch_to_tsquery('english', '"" or -')
websearch_to_tsquery('english', 'or and not')
websearch_to_tsquery('english', 'a & b | c')
websearch_to_tsquery('english', '"fat rat" or "cat dog"')
websearch_to_tsquery('simple', 'abc def:*')

-- dopasowanie
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'cat & rat')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'cat & !rat')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'fat <-> cat')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'cat <-> fat')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'fat <2> sat')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'sat <-> mat')
to_tsvector('english', 'a fat cat sat on a mat') @@ phraseto_tsquery('english', 'sat on a mat')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'ca:*')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', '!dog')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', 'fat <-> !dog')
to_tsvector('english', 'a fat cat sat on a mat') @@ to_tsquery('english', '!(fat <-> cat)')
setweight(to_tsvector('english', 'fat cat'), 'A') @@ to_tsquery('english', 'cat:A')
setweight(to_tsvector('english', 'fat cat'), 'A') @@ to_tsquery('english', 'cat:B')
strip(to_tsvector('english', 'fat cat')) @@ to_tsquery('english', 'cat <-> fat')
strip(to_tsvector('english', 'fat cat')) @@ to_tsquery('english', 'cat:A')
'fat cat' @@ 'cat'
to_tsvector('english', 'fat cats') @@ 'cats'
to_tsvector('english', 'fat cats') @@ 'cat'
'a:1 b:2'::tsvector @@ ''::tsquery
'a:1 b:3'::tsvector @@ 'a <-> b'::tsquery
'a:1 b:3'::tsvector @@ 'a <2> b'::tsquery
'a:1,5 b:3,6'::tsvector @@ 'a <-> b'::tsquery
'a:1 b:2 c:3'::tsvector @@ '(a <-> b) <-> c'::tsquery
'a:1 b:2 c:3'::tsvector @@ 'a <-> (b | x) <-> c'::tsquery
'a:1 b:2 c:3'::tsvector @@ 'a <2> (c | b)'::tsquery
'a:1 c:2'::tsvector @@ 'a <-> !b'::tsquery

-- ranking
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'))
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat | rat'))
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat <-> rat'))
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'dog'))
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 1)
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 2)
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 4)
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 8)
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 16)
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 32)
ts_rank(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'), 1|32)
ts_rank('{0.1, 0.2, 0.4, 1.0}', setweight(to_tsvector('english', 'fat cat'), 'B'), to_tsquery('english', 'cat'))
ts_rank('{1, 1, 1, 1}', setweight(to_tsvector('english', 'fat cat'), 'B'), to_tsquery('english', 'cat'))
ts_rank(strip(to_tsvector('english', 'fat cat fat')), to_tsquery('english', 'fat'))
ts_rank_cd(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat & rat'))
ts_rank_cd(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat | rat'))
ts_rank_cd(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'fat <-> rat'))
ts_rank_cd(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'cat & mat'), 2)
ts_rank_cd(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'cat & mat'), 4)
ts_rank_cd(to_tsvector('english', 'a fat cat sat on a mat and ate a fat rat'), to_tsquery('english', 'cat & mat'), 8|16|32)
ts_rank_cd(strip(to_tsvector('english', 'fat cat')), to_tsquery('english', 'cat'))

-- ts_headline
ts_headline('english', 'The most common type of search is to find all documents containing given query terms and return them in order of their similarity to the query.', to_tsquery('english', 'query & similarity'))
ts_headline('english', 'The most common type of search is to find all documents containing given query terms and return them in order of their similarity to the query.', to_tsquery('english', 'search & term'), 'MaxWords=10, MinWords=5')
ts_headline('english', 'The most common type of search is to find all documents containing given query terms and return them in order of their similarity to the query.', to_tsquery('english', 'query'), 'StartSel = <, StopSel = >')
ts_headline('english', 'The most common type of search is to find all documents containing given query terms and return them in order of their similarity to the query.', to_tsquery('english', 'query'), 'HighlightAll=true')
ts_headline('english', 'The most common type of search is to find all documents containing given query terms and return them in order of their similarity to the query.', to_tsquery('english', 'query & order'), 'MaxFragments=2, MaxWords=5, MinWords=2, FragmentDelimiter=" ... "')
ts_headline('english', 'The most common type of search is to find all documents containing given query terms and return them in order of their similarity to the query.', to_tsquery('english', 'documents <-> containing'))
ts_headline('english', 'The most common type of search', to_tsquery('english', 'elephant'))
ts_headline('english', '<b>Bold</b> fat cat', to_tsquery('english', 'cat'))
ts_headline('simple', 'a fat cat', to_tsquery('simple', 'cat'), 'ShortWord=0')
ts_headline('english', 'one two three four five six seven eight nine ten', to_tsquery('english', 'five'), 'MaxWords=3, MinWords=1')
ts_headline('english', 'fat cat', to_tsquery('english', 'cat'), 'MaxWords=1, MinWords=2')
ts_headline('english', 'fat cat', to_tsquery('english', 'cat'), 'Unknown=1')
