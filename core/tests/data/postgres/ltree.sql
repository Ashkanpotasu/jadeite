-- mode: statements
-- Sonda zgodności rozszerzenia `ltree` z PostgreSQL 19 (27e4).

CREATE EXTENSION ltree;

-- Parsowanie i wypisywanie ltree, lquery, ltxtquery
SELECT ''::ltree;
SELECT 'Top.Science.Astronomy'::ltree;
SELECT 'foo-bar.baz_1.alpha'::ltree;
SELECT 'Top.*{1,2}.sport*@'::lquery;
SELECT '!a|b%.c*{,3}'::lquery;
SELECT '*{0,}'::lquery;
SELECT '*{,}'::lquery;
SELECT 'a{1,1}'::lquery;
SELECT 'Europe & Russia* & !Transportation'::ltxtquery;
SELECT 'a & (b | c)'::ltxtquery;
SELECT '!(a | b)'::ltxtquery;
SELECT 'foo_bar@%*'::ltxtquery;

-- Limity i błędy składni
SELECT nlevel(repeat('a', 1000)::ltree);
SELECT repeat('a', 1001)::ltree;
SELECT '.a'::ltree;
SELECT 'a.'::ltree;
SELECT 'a..b'::ltree;
SELECT 'a b'::ltree;
SELECT 'a/b'::ltree;
SELECT 'a..b'::lquery;
SELECT 'a{2,1}'::lquery;
SELECT 'a{}'::lquery;
SELECT 'a{99999}'::lquery;
SELECT '!'::lquery;
SELECT ''::ltxtquery;
SELECT '   '::ltxtquery;
SELECT 'a &'::ltxtquery;
SELECT '(a'::ltxtquery;
SELECT 'a b'::ltxtquery;

-- Porównania i porządek
SELECT 'a.b'::ltree = 'a.b'::ltree;
SELECT 'a.b'::ltree <> 'a.c'::ltree;
SELECT 'a.b'::ltree < 'a.b.c'::ltree;
SELECT 'a.c'::ltree < 'ab'::ltree;
SELECT ''::ltree < 'a'::ltree;
SELECT 'a'::lquery = 'a'::lquery;
SELECT 'a'::ltxtquery = 'a'::ltxtquery;
SELECT p FROM (VALUES ('b'::ltree), ('a.c'::ltree), ('ab'::ltree), ('a.b'::ltree), (''::ltree), ('a'::ltree), ('a.b.c'::ltree)) t(p) ORDER BY p;

-- Funkcje drzewiaste
SELECT nlevel(''::ltree);
SELECT nlevel('Top.Child1.Child2'::ltree);
SELECT subltree('Top.Child1.Child2'::ltree, 1, 2);
SELECT subltree('Top.Child1.Child2'::ltree, 0, 0);
SELECT subltree('Top.Child1.Child2'::ltree, 2, 2);
SELECT subpath('Top.Child1.Child2'::ltree, 0, 2);
SELECT subpath('Top.Child1.Child2'::ltree, 1);
SELECT subpath('Top.Child1.Child2'::ltree, -2, 1);
SELECT subpath('Top.Child1.Child2'::ltree, 0, -1);
SELECT subpath('Top.Child1.Child2'::ltree, 3);
SELECT subpath('Top.Child1.Child2'::ltree, 3, 0);
SELECT subpath('Top.Child1.Child2'::ltree, -5, 1);
SELECT index('0.1.2.3.5.4.5.6.8.5.6.8'::ltree, '5.6'::ltree);
SELECT index('0.1.2.3.5.4.5.6.8.5.6.8'::ltree, '5.6'::ltree, 7);
SELECT index('a.b.c.b.c'::ltree, 'b.c'::ltree, -2);
SELECT index('a.b'::ltree, ''::ltree);
SELECT index('a.b'::ltree, 'z'::ltree);
SELECT text2ltree('Top.Science');
SELECT ltree2text('Top.Science'::ltree);
SELECT lca('1.2.3'::ltree, '1.2.3.4'::ltree);
SELECT lca('1.2.3'::ltree, '1.2.5'::ltree, '1.2.8'::ltree);
SELECT lca('a.b.1'::ltree, 'a.b.2'::ltree, 'a.b.3'::ltree, 'a.b.4'::ltree, 'a.b.5'::ltree, 'a.b.6'::ltree, 'a.b.7'::ltree, 'a.b.8'::ltree);
SELECT lca(ARRAY['1.2.3'::ltree, '1.2.4'::ltree]);
SELECT lca(ARRAY[]::ltree[]);
SELECT lca(ARRAY['1.2'::ltree, NULL]);
SELECT lca('1'::ltree, '1.2'::ltree);

-- Operatory na ltree
SELECT 'Top.Science'::ltree @> 'Top.Science.Astronomy'::ltree;
SELECT 'Top.Science.Astronomy'::ltree <@ 'Top.Science'::ltree;
SELECT 'Top'::ltree @> 'Top'::ltree;
SELECT 'Top.A'::ltree @> 'Top.B'::ltree;
SELECT ''::ltree @> 'Top'::ltree;
SELECT 'Top.Science.Astronomy'::ltree ~ 'Top.*{1,2}.Astro*'::lquery;
SELECT 'Top.*{1,2}.Astro*'::lquery ~ 'Top.Science.Astronomy'::ltree;
SELECT 'Top.Science.foo_bar_baz'::ltree ~ 'Top.*.foo_bar%'::lquery;
SELECT 'Top.Science.foo_barbaz'::ltree ~ 'Top.*.foo_bar%'::lquery;
SELECT 'foo1_bar2_baz'::ltree ~ '*.foo_bar%*'::lquery;
SELECT 'foo1_br2_baz'::ltree ~ '*.foo_bar%*'::lquery;
SELECT 'Top.Sport'::ltree ~ 'Top.!music.sport@'::lquery;
SELECT 'Top.Science.Music'::ltree ? ARRAY['Top.Sport'::lquery, 'Top.*.music@'::lquery, NULL];
SELECT ARRAY['Top.No'::lquery] ? 'Top.Science'::ltree;
SELECT 'Top.Europe.Russia_East'::ltree @ 'Europe & Russia*% & !Transport'::ltxtquery;
SELECT 'Europe & !Russia*'::ltxtquery @ 'Top.Europe.Russia'::ltree;
SELECT 'a.b'::ltree || 'c.d'::ltree;
SELECT 'a.b'::ltree || 'c.d'::text;
SELECT 'a'::text || 'b.c'::ltree;
SELECT ''::ltree || 'a'::ltree;

-- Operatory na ltree[] i wyodrębnianie
SELECT ARRAY['Top.Science.Bio'::ltree, NULL, 'Top.Sport.Tennis'::ltree] @> 'Top.Science.Bio.Cell'::ltree;
SELECT 'Top.Science.Bio.Cell'::ltree <@ ARRAY['Top.Science.Bio'::ltree, NULL, 'Top.Sport.Tennis'::ltree];
SELECT ARRAY['Top.Science.Bio'::ltree, NULL, 'Top.Sport.Tennis'::ltree] <@ 'Top.Sport'::ltree;
SELECT 'Top.Sport'::ltree @> ARRAY['Top.Science.Bio'::ltree, NULL, 'Top.Sport.Tennis'::ltree];
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] ~ '*.tenn*@'::lquery;
SELECT '*.tenn*@'::lquery ~ ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree];
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] ? ARRAY['*.golf'::lquery, '*.Bio'::lquery];
SELECT ARRAY['*.golf'::lquery, '*.Bio'::lquery] ? ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree];
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] @ 'tennis@ & !golf'::ltxtquery;
SELECT 'tennis@ & !golf'::ltxtquery @ ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree];
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] ?@> 'Top.Science.Bio.Cell'::ltree;
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] ?<@ 'Top.Sport'::ltree;
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] ?~ '*.tenn*@'::lquery;
SELECT ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree] ?@ 'tennis@'::ltxtquery;
SELECT ARRAY['Top.Science.Bio'::ltree] ?@> 'Missing'::ltree;

-- Katalog i zmiana schematu
SELECT opcname FROM pg_opclass WHERE opcname IN ('ltree_ops', 'gist_ltree_ops', 'gist__ltree_ops') ORDER BY opcname;
CREATE TABLE lt_t (id int PRIMARY KEY, p ltree, arr ltree[]);
CREATE INDEX lt_bt ON lt_t USING btree (p ltree_ops);
CREATE INDEX lt_gist ON lt_t USING gist (p gist_ltree_ops(siglen = 32));
CREATE INDEX lt_arr_gist ON lt_t USING gist (arr gist__ltree_ops(siglen = 32));
CREATE SCHEMA lt_ext;
ALTER EXTENSION ltree SET SCHEMA lt_ext;
DROP EXTENSION ltree CASCADE;
