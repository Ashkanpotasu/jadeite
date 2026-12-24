-- mode: statements
-- Raporty (0.11.0, 23c): GROUPING SETS, WITHIN GROUP, FETCH WITH TIES, EXCLUDE i okna oparte na innych.

CREATE TABLE sales (id int PRIMARY KEY, region text, product text, amount int, price numeric, at timestamp)
INSERT INTO sales VALUES (1, 'N', 'a', 10, 1.5, '2026-01-01'), (2, 'N', 'b', 20, 2.5, '2026-01-02'), (3, 'S', 'a', 30, 3.5, '2026-01-03'), (4, 'S', 'a', 40, NULL, NULL), (5, NULL, 'b', 50, 5.0, '2026-02-01'), (6, 'S', 'c', 40, 6.0, '2026-02-02')
SELECT region, product, sum(amount), grouping(region, product) FROM sales GROUP BY ROLLUP (region, product) ORDER BY 4, 1, 2
SELECT region, product, count(*), grouping(region), grouping(product) FROM sales GROUP BY CUBE (region, product) ORDER BY 4, 5, 1, 2
SELECT region, product, sum(amount) FROM sales GROUP BY GROUPING SETS ((region), (product), ()) ORDER BY 1, 2, 3
SELECT region, product, sum(amount) FROM sales GROUP BY region, ROLLUP (product) ORDER BY 1, 2, 3
SELECT region, product, sum(amount) FROM sales GROUP BY GROUPING SETS (ROLLUP (region, product), CUBE (region)) ORDER BY 1, 2, 3
SELECT region, product, sum(amount) FROM sales GROUP BY DISTINCT GROUPING SETS (ROLLUP (region, product), CUBE (region)) ORDER BY 1, 2, 3
SELECT region, sum(amount) FROM sales GROUP BY ALL ORDER BY 1
SELECT upper(region), product, sum(amount) + 1 FROM sales GROUP BY ALL ORDER BY 1, 2
SELECT count(*) FROM sales GROUP BY ALL
SELECT region FROM sales GROUP BY ALL region ORDER BY 1
SELECT count(*) FROM sales WHERE false GROUP BY ROLLUP (region)
SELECT count(*) FROM sales WHERE false GROUP BY GROUPING SETS ((), (), (region))
SELECT 1 FROM sales GROUP BY ()
SELECT region FROM sales GROUP BY ()
SELECT grouping(amount) FROM sales GROUP BY region
SELECT grouping(region) FROM sales
SELECT region, id FROM sales GROUP BY ROLLUP (id)
SELECT region, id FROM sales GROUP BY id, ROLLUP (product) ORDER BY 2, 1 LIMIT 3
SELECT region, sum(amount) FROM sales GROUP BY ROLLUP (region) HAVING grouping(region) = 1
SELECT region, sum(amount), rank() OVER (PARTITION BY grouping(region) ORDER BY sum(amount) DESC) FROM sales GROUP BY ROLLUP (region) ORDER BY 1, 2
SELECT 'x', count(*) FROM sales GROUP BY ROLLUP (1) ORDER BY 1
SELECT amount / 20, count(*) FROM sales GROUP BY ROLLUP (amount / 20) ORDER BY 1
SELECT (SELECT max(s.id) FROM sales s WHERE s.region = x.region), count(*) FROM sales x GROUP BY ROLLUP (x.region) ORDER BY 1, 2
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY amount), percentile_disc(0.5) WITHIN GROUP (ORDER BY amount), mode() WITHIN GROUP (ORDER BY amount) FROM sales
SELECT percentile_cont(ARRAY[0, 0.25, NULL, 1]) WITHIN GROUP (ORDER BY price), percentile_disc(ARRAY[[0.1, 0.9], [0.5, 1]]) WITHIN GROUP (ORDER BY region DESC) FROM sales
SELECT percentile_cont(0.3) WITHIN GROUP (ORDER BY at - timestamp '2026-01-01') FROM sales
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY region) FROM sales
SELECT percentile_cont(1.5) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT percentile_cont(1.5) WITHIN GROUP (ORDER BY amount) FROM sales WHERE false
SELECT rank(30) WITHIN GROUP (ORDER BY amount), dense_rank(45) WITHIN GROUP (ORDER BY amount), percent_rank(40) WITHIN GROUP (ORDER BY amount), cume_dist(40) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT rank('N', 15) WITHIN GROUP (ORDER BY region NULLS FIRST, amount DESC) FROM sales
SELECT rank(1, 2) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT rank('x') WITHIN GROUP (ORDER BY amount) FROM sales
SELECT rank(1) FROM sales
SELECT rank(1) OVER () FROM sales
SELECT mode(1) FROM sales
SELECT percentile_cont(0.5) FROM sales
SELECT percentile_cont(0.5, 1) FROM sales
SELECT sum(amount) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT lower('a') WITHIN GROUP (ORDER BY amount) FROM sales
SELECT mode() WITHIN GROUP (ORDER BY amount) OVER () FROM sales
SELECT region, percentile_disc(0.5) WITHIN GROUP (ORDER BY amount) FILTER (WHERE amount > 10) FROM sales GROUP BY region ORDER BY 1
SELECT product, percentile_disc(length(product) / 2.0) WITHIN GROUP (ORDER BY amount) FROM sales GROUP BY product ORDER BY 1
SELECT percentile_disc(amount / 100.0) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT percentile_disc(max(amount)) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT rank(id) WITHIN GROUP (ORDER BY amount) FROM sales GROUP BY ROLLUP (id) ORDER BY 1
SELECT amount FROM sales ORDER BY amount DESC FETCH FIRST 2 ROWS WITH TIES
SELECT amount FROM sales ORDER BY amount DESC FETCH FIRST 1 ROW WITH TIES
SELECT id, amount FROM sales ORDER BY amount DESC OFFSET 1 FETCH NEXT ROW WITH TIES
SELECT amount FROM sales ORDER BY amount FETCH FIRST 0 ROWS WITH TIES
SELECT amount FROM sales FETCH FIRST 2 ROWS WITH TIES
SELECT DISTINCT amount FROM sales ORDER BY amount DESC FETCH FIRST 2 ROWS WITH TIES
SELECT region FROM sales UNION ALL SELECT product FROM sales ORDER BY 1 FETCH FIRST 1 ROW WITH TIES
SELECT id FROM sales ORDER BY amount FETCH FIRST (NULL) ROWS WITH TIES
SELECT id, generate_series(1, 2) FROM sales ORDER BY amount DESC, 2 FETCH FIRST 3 ROWS WITH TIES
SELECT id FROM sales ORDER BY amount FETCH FIRST 1 ROW WITH TIES FOR UPDATE SKIP LOCKED
SELECT id, sum(amount) OVER (ORDER BY amount ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE CURRENT ROW) FROM sales ORDER BY 1
SELECT id, array_agg(id) OVER (ORDER BY amount RANGE UNBOUNDED PRECEDING EXCLUDE GROUP), array_agg(id) OVER (ORDER BY amount RANGE UNBOUNDED PRECEDING EXCLUDE TIES), array_agg(id) OVER (ORDER BY amount RANGE UNBOUNDED PRECEDING EXCLUDE NO OTHERS) FROM sales ORDER BY 1
SELECT id, first_value(id) OVER w, last_value(id) OVER w, nth_value(id, 2) OVER w, count(*) OVER w FROM sales WINDOW w AS (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW) ORDER BY 1
SELECT id, sum(amount) OVER (w ORDER BY id), sum(amount) OVER (w), rank() OVER (w2 ROWS 1 PRECEDING) FROM sales WINDOW w AS (PARTITION BY product), w2 AS (w ORDER BY amount) ORDER BY 1
SELECT sum(amount) OVER (w PARTITION BY id) FROM sales WINDOW w AS ()
SELECT sum(amount) OVER (w ORDER BY id) FROM sales WINDOW w AS (ORDER BY id)
SELECT sum(amount) OVER (w) FROM sales WINDOW w AS (ROWS 1 PRECEDING)
SELECT sum(amount) OVER (w2) FROM sales WINDOW w AS (w2), w2 AS ()
SELECT 5, count(*) + 5 FROM sales GROUP BY ROLLUP (1) ORDER BY 1
SELECT amount + 1, amount, count(*) FROM sales GROUP BY ROLLUP (amount, amount + 1) ORDER BY 1, 2, 3
SELECT region, product FROM sales GROUP BY ROLLUP ((region, product)) ORDER BY 1, 2
SELECT region, product FROM sales GROUP BY (region, product) ORDER BY 1, 2
SELECT region, count(*) FROM sales GROUP BY region, region, ROLLUP (region) ORDER BY 1, 2
SELECT region, count(*) FROM sales GROUP BY DISTINCT ROLLUP (region), ROLLUP (region) ORDER BY 1, 2
SELECT region, count(*) FROM sales GROUP BY ROLLUP (region), ROLLUP (region) ORDER BY 1, 2
SELECT region AS r, count(*) FROM sales GROUP BY CUBE (r) ORDER BY 1, 2
SELECT region, grouping(1) FROM sales GROUP BY region
SELECT sum(grouping(region)) FROM sales GROUP BY region
SELECT region FROM sales WHERE grouping(region) = 0 GROUP BY region
SELECT DISTINCT grouping(region, product) FROM sales GROUP BY CUBE (region, product) ORDER BY 1
SELECT region, grouping(region) FROM sales GROUP BY region ORDER BY grouping(region), region
SELECT id, region, amount FROM sales GROUP BY GROUPING SETS ((id, product), (id)) ORDER BY 1, 2, 3 LIMIT 4
SELECT id, region FROM sales GROUP BY GROUPING SETS ((id), ())
SELECT row_number() OVER (ORDER BY region), region FROM sales GROUP BY ALL ORDER BY 1
SELECT generate_series(1, 2) AS g, count(*) FROM sales GROUP BY ALL ORDER BY 1
SELECT * FROM (SELECT region, product FROM sales) x GROUP BY ALL ORDER BY 1, 2
SELECT generate_series(1, 2) AS g, region, count(*) FROM sales GROUP BY ROLLUP (g, region) ORDER BY 1, 2, 3
SELECT s.region, sum(s.amount) FROM sales s JOIN sales t ON s.id = t.id GROUP BY ROLLUP (s.region) HAVING sum(s.amount) > 40 ORDER BY 1, 2
SELECT count(*) FROM sales GROUP BY CUBE (id, region, product, amount, price, at, id + 1, id + 2, id + 3, id + 4, id + 5, id + 6, id + 7)
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY price), percentile_cont(0.33) WITHIN GROUP (ORDER BY amount::float8 / 3) FROM sales
SELECT percentile_cont(ARRAY[0.2, 2]) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT percentile_cont(ARRAY[0.2, 2]) WITHIN GROUP (ORDER BY amount) FROM sales WHERE false
SELECT percentile_cont(ARRAY[]::float8[]) WITHIN GROUP (ORDER BY amount), percentile_disc(ARRAY[]::float8[]) WITHIN GROUP (ORDER BY region) FROM sales
SELECT percentile_cont(ARRAY[0.1, 0.5]) WITHIN GROUP (ORDER BY at - timestamp '2026-01-01') FROM sales
SELECT percentile_disc(0.5) WITHIN GROUP (ORDER BY at), percentile_disc(NULL::float8) WITHIN GROUP (ORDER BY at) FROM sales
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY at) FROM sales
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY amount, id) FROM sales
SELECT percentile_cont(1) WITHIN GROUP (ORDER BY amount DESC), percentile_cont(0.1) WITHIN GROUP (ORDER BY amount DESC) FROM sales
SELECT pg_typeof(percentile_cont(0.5) WITHIN GROUP (ORDER BY amount)), pg_typeof(percentile_disc(0.5) WITHIN GROUP (ORDER BY region::varchar(3))), pg_typeof(mode() WITHIN GROUP (ORDER BY price)), pg_typeof(rank(1) WITHIN GROUP (ORDER BY id)), pg_typeof(grouping(product)) FROM sales GROUP BY ROLLUP (product) LIMIT 1
SELECT mode() WITHIN GROUP (ORDER BY region), mode() WITHIN GROUP (ORDER BY product DESC), mode() WITHIN GROUP (ORDER BY id) FROM sales
SELECT mode() WITHIN GROUP (ORDER BY amount), rank(1) WITHIN GROUP (ORDER BY amount), percent_rank(1) WITHIN GROUP (ORDER BY amount), cume_dist(1) WITHIN GROUP (ORDER BY amount) FROM sales WHERE false
SELECT rank(NULL::int) WITHIN GROUP (ORDER BY price), rank(NULL::int) WITHIN GROUP (ORDER BY price NULLS FIRST), rank(3) WITHIN GROUP (ORDER BY price DESC) FROM sales
SELECT dense_rank('S', 35) WITHIN GROUP (ORDER BY region, amount), rank(35.5) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT rank(35.5::float8) WITHIN GROUP (ORDER BY price) FROM sales
SELECT rank(true) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT rank() WITHIN GROUP (ORDER BY amount) FROM sales
SELECT mode(1) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT percentile_cont(DISTINCT 0.5) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT percentile_cont(0.5 ORDER BY amount) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT count(*) WITHIN GROUP (ORDER BY amount) FROM sales
SELECT amount FROM sales WHERE mode() WITHIN GROUP (ORDER BY amount) = 40
SELECT id FROM sales ORDER BY product FETCH FIRST ROW WITH TIES
SELECT region FROM sales ORDER BY region DESC NULLS LAST FETCH FIRST 2 ROWS WITH TIES
SELECT product, count(*) FROM sales GROUP BY product ORDER BY count(*) FETCH FIRST 1 ROW WITH TIES
SELECT count(*) FROM (SELECT id FROM sales ORDER BY amount OFFSET 3 ROWS FETCH FIRST 1 ROW WITH TIES) x
SELECT id, count(*) OVER (EXCLUDE CURRENT ROW) FROM sales
SELECT id, count(*) OVER (ROWS UNBOUNDED PRECEDING EXCLUDE GROUP), count(*) OVER (ROWS UNBOUNDED PRECEDING EXCLUDE TIES) FROM sales ORDER BY id
SELECT id, sum(id) OVER (ORDER BY amount GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE TIES), max(id) OVER (ORDER BY amount RANGE BETWEEN 10 PRECEDING AND 10 FOLLOWING EXCLUDE GROUP) FROM sales ORDER BY id
SELECT id, count(*) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING EXCLUDE CURRENT ROW), count(*) OVER (ORDER BY amount ROWS BETWEEN 1 FOLLOWING AND 2 FOLLOWING EXCLUDE TIES) FROM sales ORDER BY id
SELECT id, rank() OVER (w), first_value(id) OVER (w ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM sales WINDOW w AS (PARTITION BY product ORDER BY id) ORDER BY id
SELECT id, sum(id) OVER c FROM sales WINDOW a AS (PARTITION BY product), b AS (a ORDER BY id), c AS (b ROWS 1 PRECEDING) ORDER BY id
SELECT sum(id) OVER (a) FROM sales WINDOW a AS (PARTITION BY product), a AS ()
SELECT sum(id) OVER (x) FROM sales
SELECT id, sum(id) OVER w FROM sales WINDOW w AS (ROWS 1 PRECEDING) ORDER BY id
CREATE VIEW rolled AS SELECT region, sum(amount) AS total, grouping(region) AS g FROM sales GROUP BY ROLLUP (region)
ALTER TABLE sales RENAME COLUMN region TO area
SELECT * FROM rolled ORDER BY g, region
DELETE FROM rolled
