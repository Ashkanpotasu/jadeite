package io.github.ashkanpotasu.jadeite;

import java.math.BigDecimal;
import java.math.MathContext;
import java.math.RoundingMode;
import java.util.function.Predicate;

/**
 * Najkrótsze cyfry liczb {@code double} i {@code float}, które wracają do tej samej liczby. {@link Double#toString(double)} robi to
 * poprawnie dopiero od Javy 19; starsza dodaje czasem zbędne cyfry ({@code 7.942000000000001E21}), więc tam liczymy sami.
 * Baza daje najkrótszy zapis zawsze, a wynik nie może zależeć od wersji Javy.
 */
final class Floats {
    private static final boolean JDK_IS_SHORTEST = Runtime.version().feature() >= 19;

    private Floats() {}

    static String text(double d) {
        return JDK_IS_SHORTEST ? Double.toString(d) : shortest(d);
    }

    static String text(float f) {
        return JDK_IS_SHORTEST ? Float.toString(f) : shortest(f);
    }

    /** {@code toString()} dowolnej wartości, z poprawnymi cyframi. */
    static String text(Object o) {
        return o instanceof Double d ? text(d.doubleValue()) : o instanceof Float f ? text(f.floatValue()) : o.toString();
    }

    /** To, co daje {@code Double.toString} od Javy 19. */
    static String shortest(double d) {
        String jdk = Double.toString(d);
        double abs = Math.abs(d);
        return abs == 0 || !Double.isFinite(d) ? jdk : shortest(d < 0, jdk, new BigDecimal(abs), s -> Double.parseDouble(s) == abs);
    }

    /** To, co daje {@code Float.toString} od Javy 19. */
    static String shortest(float f) {
        String jdk = Float.toString(f);
        float abs = Math.abs(f);
        return abs == 0 || !Float.isFinite(f) ? jdk : shortest(f < 0, jdk, new BigDecimal(abs), s -> Float.parseFloat(s) == abs);
    }

    /** Skraca zapis z JDK po jednej cyfrze, póki wraca do tej samej liczby; nigdy poniżej dwóch cyfr, jak {@code toString}. */
    private static String shortest(boolean negative, String jdk, BigDecimal exact, Predicate<String> same) {
        int digits = Math.max(2, new BigDecimal(jdk).stripTrailingZeros().precision());
        BigDecimal best = nearest(exact, digits, same);
        if (best == null) {
            return jdk;
        }
        while (digits > 2) {
            BigDecimal shorter = nearest(exact, --digits, same);
            if (shorter == null) {
                break;
            }
            best = shorter;
        }
        return (negative ? "-" : "") + layout(best.stripTrailingZeros());
    }

    /** Najbliższa liczba o tylu cyfrach, która wraca do tej samej; null = żadna. */
    private static BigDecimal nearest(BigDecimal exact, int digits, Predicate<String> same) {
        BigDecimal down = exact.round(new MathContext(digits, RoundingMode.DOWN));
        BigDecimal up = exact.round(new MathContext(digits, RoundingMode.UP));
        // przy potędze dwójki odstęp w dół jest o połowę mniejszy, więc bliższa z nich może nie wracać, a dalsza – tak
        boolean downIsSame = same.test(down.toString());
        boolean upIsSame = same.test(up.toString());
        if (downIsSame && upIsSame) {
            return exact.round(new MathContext(digits, RoundingMode.HALF_EVEN));
        }
        return downIsSame ? down : upIsSame ? up : null;
    }

    /** Układ jak w {@code Double.toString}: {@code 1234.5}, {@code 100.0}, a poza 10⁻³..10⁷ {@code 1.0E10}. */
    private static String layout(BigDecimal d) {
        String digits = d.unscaledValue().toString();
        int exp = digits.length() - d.scale() - 1; // wykładnik pierwszej cyfry
        if (exp >= -3 && exp < 7) {
            String plain = d.toPlainString();
            return plain.indexOf('.') < 0 ? plain + ".0" : plain;
        }
        return digits.charAt(0) + "." + (digits.length() > 1 ? digits.substring(1) : "0") + "E" + exp;
    }
}
