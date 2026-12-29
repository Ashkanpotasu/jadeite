package io.github.ashkanpotasu.jadeite;

import java.util.List;

/**
 * Summary returned by {@link JadeiteDriver#recover(java.nio.file.Path, java.nio.file.Path, String)}.
 *
 * @param tables       number of SQL tables recovered (including partitioned parent tables)
 * @param rows         number of SQL table rows recovered
 * @param rowsSkipped  number of SQL table rows skipped because their cells, overflow chains, or encoding were damaged
 * @param kvEntries    number of key-value entries recovered
 * @param kvSkipped    number of key-value entries skipped due to corruption
 * @param damagedPages number of unique damaged pages encountered in the source file
 * @param warnings     immutable list of warnings describing data loss, fallback scans, or dropped/rebuilt objects
 */
public record RecoverResult(
        long tables,
        long rows,
        long rowsSkipped,
        long kvEntries,
        long kvSkipped,
        long damagedPages,
        List<String> warnings) {

    /** Creates an immutable recovery summary. */
    public RecoverResult {
        warnings = List.copyOf(warnings);
    }
}
