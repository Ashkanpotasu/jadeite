-- Wektory jak w pgvector (8d1) i ciągi bitów jak w PostgreSQL. Wejścia dobrane tak, żeby działania były dokładne w f32
-- (małe liczby całkowite, połówki) – pgvector na procesorach z FMA może inaczej zaokrąglać ostatni bit.
-- tekst wejścia i wyjścia
'[1,2,3]'::vector
'[1.5, -2.25 , 3e2]'::vector
' [ 1 , 2 ] '::vector
'[-0,0]'::vector
'[1e-45]'::vector
'[3.4028235e38]'::vector
'[0.1,0.2,0.3]'::vector
'[1,2]'::vector(2)
'[1,2]'::vector(3)
'[1,2'::vector
'1,2]'::vector
'[1,,2]'::vector
'[1,2]x'::vector
'[]'::vector
'[a]'::vector
'[1e39]'::vector
'[nan]'::vector
'[inf]'::vector
'[-inf]'::vector
'[0x10]'::vector
'[1,2]'::vector::text
'[1,2]'::text::vector
'[1,2,3]'::halfvec
'[0.1,65504]'::halfvec
'[65520]'::halfvec
'[1e-8]'::halfvec
'[3.14159]'::halfvec
'[1,2]'::halfvec(3)
'{1:1.5,3:2}/5'::sparsevec
'{}/3'::sparsevec
'{1:0,2:1}/3'::sparsevec
'{ 1 : 1 , 2 : 2 } / 3'::sparsevec
'{3:1,1:2}/3'::sparsevec
'{1:1,1:2}/3'::sparsevec
'{4:1}/3'::sparsevec
'{0:1}/3'::sparsevec
'{1:1}/0'::sparsevec
'{1:1}'::sparsevec
'[1]'::sparsevec
'{1:1}/3x'::sparsevec
'{1:1}/3'::sparsevec(4)
-- rzutowania
'[1,0,2]'::vector::sparsevec
'{2:3}/4'::sparsevec::vector
'[1.5,2]'::vector::halfvec
'[1.5,2]'::halfvec::vector
'[1,0,2]'::halfvec::sparsevec
'{2:3}/4'::sparsevec::halfvec
'[1,2]'::vector::vector(3)
ARRAY[1,2,3]::vector
ARRAY[1.5,2.5]::vector
ARRAY[1,2]::real[]::halfvec
ARRAY[1,0,3]::sparsevec
'{1,2,3}'::double precision[]::vector
'{1,2}'::numeric[]::vector(2)
ARRAY[1,NULL]::vector
ARRAY[1,2]::vector(3)
-- odległości
'[1,2,3]'::vector <-> '[3,2,1]'
'[1,2,3]'::vector <#> '[3,2,1]'
'[1,2,3]'::vector <=> '[3,2,1]'
'[1,2,3]'::vector <+> '[3,2,1]'
'[1,2]'::vector <-> '[1,2,3]'
'[0,0]'::vector <=> '[1,1]'
'[1,1]'::vector <=> '[-1,-1]'
'[3,4]'::vector <=> '[6,8]'
l2_distance('[0,0]'::vector, '[3,4]')
inner_product('[1,2]'::vector, '[3,4]')
cosine_distance('[1,0]'::vector, '[0,1]')
l1_distance('[1,2]'::vector, '[-1,-2]')
l2_distance('[1,2]', '[3,4]')
'[1,2,3]'::halfvec <-> '[3,2,1]'
'[1,2,3]'::halfvec <#> '[3,2,1]'
'[1,2,3]'::halfvec <=> '[3,2,1]'
'[1,2,3]'::halfvec <+> '[3,2,1]'
'[1,2]'::halfvec <-> '[1,2,3]'
'{1:1,3:3}/4'::sparsevec <-> '{2:2,3:1}/4'
'{1:1,3:3}/4'::sparsevec <#> '{2:2,3:1}/4'
'{1:1,3:3}/4'::sparsevec <=> '{2:2,3:1}/4'
'{1:1,3:3}/4'::sparsevec <+> '{2:2,3:1}/4'
'{1:1}/4'::sparsevec <-> '{1:1}/5'
'{}/2'::sparsevec <=> '{1:1}/2'
'[1,2]'::vector <-> '[3,4]'::halfvec
'[1,0,2]'::vector <-> '{1:3}/3'::sparsevec
'[1,2]'::halfvec <+> '{2:2}/2'::sparsevec
'[1,2]' <-> '[3,4]'
'[1,2]' <=> '[3,4]'::vector
-- funkcje
vector_dims('[1,2,3]'::vector)
vector_dims('[1,2]'::halfvec)
vector_dims('[1,2]')
vector_norm('[3,4]')
vector_norm('[3,4]'::vector)
l2_norm('[3,4]'::halfvec)
l2_norm('{1:3,5:4}/5'::sparsevec)
l2_norm('[3,4]'::vector)
l2_normalize('[3,4]'::vector)
l2_normalize('[0,0]'::vector)
l2_normalize('[3,4]'::halfvec)
l2_normalize('{1:3,2:4}/3'::sparsevec)
l2_normalize('{}/3'::sparsevec)
l2_normalize('[1,1,1,1]'::vector)
binary_quantize('[1,-2,0,3.5,0.1,-0,7,8,9]'::vector)
binary_quantize('[1,-1]'::halfvec)
subvector('[1,2,3,4,5]'::vector, 2, 3)
subvector('[1,2,3,4,5]'::vector, 0, 3)
subvector('[1,2,3,4,5]'::vector, -5, 7)
subvector('[1,2,3,4,5]'::vector, 4, 10)
subvector('[1,2,3,4,5]'::vector, 6, 1)
subvector('[1,2,3,4,5]'::vector, 1, 0)
subvector('[1,2,3,4,5]'::vector, -2, 2)
subvector('[1,2,3]'::halfvec, 2, 2)
-- działania
'[1,2]'::vector + '[3,4]'
'[1,2]'::vector - '[3,5]'
'[1,2]'::vector * '[3,4]'
'[1,2]'::vector || '[3]'
'[1,2]'::vector + '[3]'
'[3e38]'::vector + '[3e38]'
'[-3e38]'::vector - '[3e38]'
'[1e30]'::vector * '[1e30]'
'[1e-30]'::vector * '[1e-30]'
'[0,1]'::vector * '[1e-30,0]'
'[1,2]'::halfvec + '[3,4]'
'[1,2]'::halfvec - '[3,4]'
'[1,2]'::halfvec * '[3,4]'
'[1,2]'::halfvec || '[3]'
'[60000]'::halfvec + '[60000]'
'[0.001]'::halfvec * '[0.001]'
'[1,2]'::vector + '[3,4]'::halfvec
'{1:1}/2'::sparsevec + '{1:1}/2'
-- porównania
'[1,2]'::vector = '[1,2]'
'[1,2]'::vector < '[1,3]'
'[1,2]'::vector < '[1,2,0]'
'[2]'::vector > '[1,9]'
'[-0]'::vector = '[0]'
'[1,2]'::halfvec = '[1,2]'::vector
'{1:1}/2'::sparsevec < '{2:1}/2'
'{1:-1}/2'::sparsevec < '{}/2'
'{}/2'::sparsevec < '{}/3'
'{2:1}/3'::sparsevec < '[0,1,0]'::vector
-- ciągi bitów
B'1010'
X'A5'
'101'::bit(3)
'101'::bit(4)
'101'::bit(2)
B'101'::bit(2)
B'101'::bit(5)
'101'::bit varying(2)
B'101'::bit varying(2)
'1012'::bit(4)
B'102'
X'G'
'x1f'::varbit
'b101'::bit(3)
''::varbit
'101'::bit
B'1010' & B'0110'
B'1010' | B'0110'
B'1010' # B'0110'
~B'1010'
B'1010' << 1
B'1010' >> 1
B'1010' << -1
B'1010' >> 10
B'10' || B'011'
B'101' & B'11'
B'101' = B'101'
B'101' < B'11'
B'10' < B'100'
B'1' = '1'
length(B'10101')
bit_length(B'10101')
octet_length(B'101010101')
bit_count(B'1011')
get_bit(B'1010', 0)
get_bit(B'1010', 4)
set_bit(B'1010', 1, 1)
set_bit(B'1010', 0, 2)
5::bit(8)
(-1)::bit(4)
B'1010'::integer
B'11111111111111111111111111111111'::integer
B'1'::bigint
B'1010' <~> B'0110'
B'1010' <%> B'0110'
B'0000' <%> B'0000'
B'101' <~> B'1010'
hamming_distance(B'1111', B'0000')
jaccard_distance(B'1100', B'1110')
'101' <~> '011'
-- agregaty
(SELECT avg(v) FROM (VALUES ('[1,2]'::vector), ('[3,5]'), (NULL)) t(v))
(SELECT sum(v) FROM (VALUES ('[1,2]'::vector), ('[3,5]')) t(v))
(SELECT avg(v) FROM (VALUES ('[1,2]'::halfvec), ('[2,2]')) t(v))
(SELECT sum(v) FROM (VALUES ('[1,2]'::halfvec), ('[3,5]')) t(v))
(SELECT avg(v) FROM (VALUES ('[1,2]'::vector), ('[3]')) t(v))
(SELECT sum(v) FROM (VALUES ('[1,2]'::vector), ('[3]')) t(v))
(SELECT avg(v) FROM (VALUES (NULL::vector)) t(v))
(SELECT sum(v) FROM (VALUES ('[1,2]'::vector)) t(v) WHERE false)
(SELECT avg(v) FROM (VALUES ('[60000]'::halfvec), ('[60000]')) t(v))
