//! Tabele i widoki `pg_catalog`: nazwy, numery i kolumny takie jak w PostgreSQL 19 (odczytane z działającego serwera). Kolejność alfabetyczna.

use super::super::catalog::Column;
use super::super::oid::RegKind;
use super::super::types::DataType;

pub struct Catalog {
    pub name: &'static str,
    pub oid: u32,
    pub view: bool,
    /// `nazwa:typ`, `!` na końcu = NOT NULL.
    pub columns: &'static str,
}

/// Kolumna: nazwa, nazwa typu z PostgreSQL, NOT NULL.
pub struct Spec {
    pub name: &'static str,
    pub ty: &'static str,
    pub not_null: bool,
}

impl Catalog {
    pub fn specs(&self) -> impl Iterator<Item = Spec> {
        self.columns.split_whitespace().filter_map(|c| {
            let (name, ty) = c.split_once(':')?;
            Some(Spec { name, ty: ty.trim_end_matches('!'), not_null: ty.ends_with('!') })
        })
    }
}

/// Miejsce tabeli na liście [`CATALOGS`].
pub fn spec(name: &str) -> Option<usize> {
    CATALOGS.binary_search_by(|c| c.name.cmp(name)).ok()
}

pub fn is_catalog(name: &str) -> bool {
    name.starts_with("pg_") && spec(name).is_some()
}

/// Nasz typ dla typu z PostgreSQL. Czego nie mamy (`name`, `"char"`, `xid`, `pg_node_tree`), jest tekstem albo liczbą.
pub fn data_type(name: &str) -> DataType {
    if let Some(e) = name.strip_suffix("[]") {
        return data_type(e).array_of();
    }
    match name {
        "oid" => DataType::Oid,
        "int2" => DataType::SmallInt,
        "int4" => DataType::Integer,
        "int8" => DataType::BigInt,
        "bool" => DataType::Boolean,
        "float4" => DataType::Real,
        "float8" => DataType::Double,
        "numeric" => DataType::Numeric(None),
        "bytea" => DataType::Bytea,
        "inet" => DataType::Inet,
        "timestamptz" => DataType::Timestamptz(6),
        "interval" => DataType::Interval(super::super::interval::IntervalFields::All, None),
        "name" => DataType::Varchar(Some(63)),
        "char" => DataType::Varchar(Some(1)),
        "xid" => DataType::BigInt,
        "int2vector" => DataType::SmallInt.array_of(),
        "oidvector" => DataType::Oid.array_of(),
        "regproc" => DataType::Reg(RegKind::Proc),
        "regtype" => DataType::Reg(RegKind::Type),
        _ => DataType::Text,
    }
}

pub fn columns(c: &Catalog) -> Vec<Column> {
    c.specs().map(|s| Column { not_null: s.not_null, ..Column::plain(s.name.into(), data_type(s.ty)) }).collect()
}

pub const CATALOGS: &[Catalog] = &[
    Catalog {
        name: "pg_aggregate",
        oid: 2600,
        view: false,
        columns: "aggfnoid:regproc! aggkind:char! aggnumdirectargs:int2! aggtransfn:regproc! aggfinalfn:regproc! aggcombinefn:regproc! aggserialfn:regproc! \
             aggdeserialfn:regproc! aggmtransfn:regproc! aggminvtransfn:regproc! aggmfinalfn:regproc! aggfinalextra:bool! aggmfinalextra:bool! \
             aggfinalmodify:char! aggmfinalmodify:char! aggsortop:oid! aggtranstype:oid! aggtransspace:int4! aggmtranstype:oid! aggmtransspace:int4! \
             agginitval:text aggminitval:text",
    },
    Catalog {
        name: "pg_aios",
        oid: 12392,
        view: true,
        columns: "pid:int4 io_id:int4 io_generation:int8 state:text operation:text off:int8 length:int8 target:text handle_data_len:int2 raw_result:int4 \
             result:text target_desc:text f_sync:bool f_localmem:bool f_buffered:bool",
    },
    Catalog {
        name: "pg_am",
        oid: 2601,
        view: false,
        columns: "oid:oid! amname:name! amhandler:regproc! amtype:char!",
    },
    Catalog {
        name: "pg_amop",
        oid: 2602,
        view: false,
        columns: "oid:oid! amopfamily:oid! amoplefttype:oid! amoprighttype:oid! amopstrategy:int2! amoppurpose:char! amopopr:oid! amopmethod:oid! \
             amopsortfamily:oid!",
    },
    Catalog {
        name: "pg_amproc",
        oid: 2603,
        view: false,
        columns: "oid:oid! amprocfamily:oid! amproclefttype:oid! amprocrighttype:oid! amprocnum:int2! amproc:regproc!",
    },
    Catalog {
        name: "pg_attrdef",
        oid: 2604,
        view: false,
        columns: "oid:oid! adrelid:oid! adnum:int2! adbin:pg_node_tree!",
    },
    Catalog {
        name: "pg_attribute",
        oid: 1249,
        view: false,
        columns: "attrelid:oid! attname:name! atttypid:oid! attlen:int2! attnum:int2! atttypmod:int4! attndims:int2! attbyval:bool! attalign:char! \
             attstorage:char! attcompression:char! attnotnull:bool! atthasdef:bool! atthasmissing:bool! attidentity:char! attgenerated:char! \
             attisdropped:bool! attislocal:bool! attinhcount:int2! attcollation:oid! attstattarget:int2 attacl:aclitem[] attoptions:text[] \
             attfdwoptions:text[] attmissingval:anyarray",
    },
    Catalog {
        name: "pg_auth_members",
        oid: 1261,
        view: false,
        columns: "oid:oid! roleid:oid! member:oid! grantor:oid! admin_option:bool! inherit_option:bool! set_option:bool!",
    },
    Catalog {
        name: "pg_authid",
        oid: 1260,
        view: false,
        columns: "oid:oid! rolname:name! rolsuper:bool! rolinherit:bool! rolcreaterole:bool! rolcreatedb:bool! rolcanlogin:bool! rolreplication:bool! \
             rolbypassrls:bool! rolconnlimit:int4! rolpassword:text rolvaliduntil:timestamptz",
    },
    Catalog {
        name: "pg_available_extension_versions",
        oid: 12091,
        view: true,
        columns: "name:name version:text installed:bool superuser:bool trusted:bool relocatable:bool schema:name requires:name[] location:text comment:text",
    },
    Catalog {
        name: "pg_available_extensions",
        oid: 12086,
        view: true,
        columns: "name:name default_version:text installed_version:text location:text comment:text",
    },
    Catalog {
        name: "pg_backend_memory_contexts",
        oid: 12152,
        view: true,
        columns: "name:text ident:text type:text level:int4 path:int4[] total_bytes:int8 total_nblocks:int8 free_bytes:int8 free_chunks:int8 used_bytes:int8",
    },
    Catalog {
        name: "pg_cast",
        oid: 2605,
        view: false,
        columns: "oid:oid! castsource:oid! casttarget:oid! castfunc:oid! castcontext:char! castmethod:char!",
    },
    Catalog {
        name: "pg_class",
        oid: 1259,
        view: false,
        columns: "oid:oid! relname:name! relnamespace:oid! reltype:oid! reloftype:oid! relowner:oid! relam:oid! relfilenode:oid! reltablespace:oid! \
             relpages:int4! reltuples:float4! relallvisible:int4! relallfrozen:int4! reltoastrelid:oid! relhasindex:bool! relisshared:bool! \
             relpersistence:char! relkind:char! relnatts:int2! relchecks:int2! relhasrules:bool! relhastriggers:bool! relhassubclass:bool! \
             relrowsecurity:bool! relforcerowsecurity:bool! relispopulated:bool! relreplident:char! relispartition:bool! relrewrite:oid! \
             relfrozenxid:xid! relminmxid:xid! relacl:aclitem[] reloptions:text[] relpartbound:pg_node_tree",
    },
    Catalog {
        name: "pg_collation",
        oid: 3456,
        view: false,
        columns: "oid:oid! collname:name! collnamespace:oid! collowner:oid! collprovider:char! collisdeterministic:bool! collencoding:int4! collcollate:text \
             collctype:text colllocale:text collicurules:text collversion:text",
    },
    Catalog {
        name: "pg_config",
        oid: 12136,
        view: true,
        columns: "name:text setting:text",
    },
    Catalog {
        name: "pg_constraint",
        oid: 2606,
        view: false,
        columns: "oid:oid! conname:name! connamespace:oid! contype:char! condeferrable:bool! condeferred:bool! conenforced:bool! convalidated:bool! \
             conrelid:oid! contypid:oid! conindid:oid! conparentid:oid! confrelid:oid! confupdtype:char! confdeltype:char! confmatchtype:char! \
             conislocal:bool! coninhcount:int2! connoinherit:bool! conperiod:bool! conkey:int2[] confkey:int2[] conpfeqop:oid[] conppeqop:oid[] \
             conffeqop:oid[] confdelsetcols:int2[] conexclop:oid[] conbin:pg_node_tree",
    },
    Catalog {
        name: "pg_conversion",
        oid: 2607,
        view: false,
        columns: "oid:oid! conname:name! connamespace:oid! conowner:oid! conforencoding:int4! contoencoding:int4! conproc:regproc! condefault:bool!",
    },
    Catalog {
        name: "pg_cursors",
        oid: 12082,
        view: true,
        columns: "name:text statement:text is_holdable:bool is_binary:bool is_scrollable:bool creation_time:timestamptz",
    },
    Catalog {
        name: "pg_database",
        oid: 1262,
        view: false,
        columns: "oid:oid! datname:name! datdba:oid! encoding:int4! datlocprovider:char! datistemplate:bool! datallowconn:bool! dathasloginevt:bool! \
             datconnlimit:int4! datfrozenxid:xid! datminmxid:xid! dattablespace:oid! datcollate:text! datctype:text! datlocale:text daticurules:text \
             datcollversion:text datacl:aclitem[]",
    },
    Catalog {
        name: "pg_db_role_setting",
        oid: 2964,
        view: false,
        columns: "setdatabase:oid! setrole:oid! setconfig:text[]",
    },
    Catalog {
        name: "pg_default_acl",
        oid: 826,
        view: false,
        columns: "oid:oid! defaclrole:oid! defaclnamespace:oid! defaclobjtype:char! defaclacl:aclitem[]!",
    },
    Catalog {
        name: "pg_depend",
        oid: 2608,
        view: false,
        columns: "classid:oid! objid:oid! objsubid:int4! refclassid:oid! refobjid:oid! refobjsubid:int4! deptype:char!",
    },
    Catalog {
        name: "pg_description",
        oid: 2609,
        view: false,
        columns: "objoid:oid! classoid:oid! objsubid:int4! description:text!",
    },
    Catalog {
        name: "pg_dsm_registry_allocations",
        oid: 12148,
        view: true,
        columns: "name:text type:text size:int8",
    },
    Catalog {
        name: "pg_enum",
        oid: 3501,
        view: false,
        columns: "oid:oid! enumtypid:oid! enumsortorder:float4! enumlabel:name!",
    },
    Catalog {
        name: "pg_event_trigger",
        oid: 3466,
        view: false,
        columns: "oid:oid! evtname:name! evtevent:name! evtowner:oid! evtfoid:oid! evtenabled:char! evttags:text[]",
    },
    Catalog {
        name: "pg_extension",
        oid: 3079,
        view: false,
        columns: "oid:oid! extname:name! extowner:oid! extnamespace:oid! extrelocatable:bool! extversion:text! extconfig:oid[] extcondition:text[]",
    },
    Catalog {
        name: "pg_file_settings",
        oid: 12116,
        view: true,
        columns: "sourcefile:text sourceline:int4 seqno:int4 name:text setting:text applied:bool error:text",
    },
    Catalog {
        name: "pg_foreign_data_wrapper",
        oid: 2328,
        view: false,
        columns: "oid:oid! fdwname:name! fdwowner:oid! fdwhandler:oid! fdwvalidator:oid! fdwconnection:oid! fdwacl:aclitem[] fdwoptions:text[]",
    },
    Catalog {
        name: "pg_foreign_server",
        oid: 1417,
        view: false,
        columns: "oid:oid! srvname:name! srvowner:oid! srvfdw:oid! srvtype:text srvversion:text srvacl:aclitem[] srvoptions:text[]",
    },
    Catalog {
        name: "pg_foreign_table",
        oid: 3118,
        view: false,
        columns: "ftrelid:oid! ftserver:oid! ftoptions:text[]",
    },
    Catalog {
        name: "pg_group",
        oid: 12010,
        view: true,
        columns: "groname:name grosysid:oid grolist:oid[]",
    },
    Catalog {
        name: "pg_hba_file_rules",
        oid: 12120,
        view: true,
        columns: "rule_number:int4 file_name:text line_number:int4 type:text database:text[] user_name:text[] address:text netmask:text auth_method:text \
             options:text[] error:text",
    },
    Catalog {
        name: "pg_ident_file_mappings",
        oid: 12124,
        view: true,
        columns: "map_number:int4 file_name:text line_number:int4 map_name:text sys_name:text pg_username:text error:text",
    },
    Catalog {
        name: "pg_index",
        oid: 2610,
        view: false,
        columns: "indexrelid:oid! indrelid:oid! indnatts:int2! indnkeyatts:int2! indisunique:bool! indnullsnotdistinct:bool! indisprimary:bool! \
             indisexclusion:bool! indimmediate:bool! indisclustered:bool! indisvalid:bool! indcheckxmin:bool! indisready:bool! indislive:bool! \
             indisreplident:bool! indkey:int2vector! indcollation:oidvector! indclass:oidvector! indoption:int2vector! indexprs:pg_node_tree \
             indpred:pg_node_tree",
    },
    Catalog {
        name: "pg_indexes",
        oid: 12043,
        view: true,
        columns: "schemaname:name tablename:name indexname:name tablespace:name indexdef:text",
    },
    Catalog {
        name: "pg_inherits",
        oid: 2611,
        view: false,
        columns: "inhrelid:oid! inhparent:oid! inhseqno:int4! inhdetachpending:bool!",
    },
    Catalog {
        name: "pg_init_privs",
        oid: 3394,
        view: false,
        columns: "objoid:oid! classoid:oid! objsubid:int4! privtype:char! initprivs:aclitem[]!",
    },
    Catalog {
        name: "pg_language",
        oid: 2612,
        view: false,
        columns: "oid:oid! lanname:name! lanowner:oid! lanispl:bool! lanpltrusted:bool! lanplcallfoid:oid! laninline:oid! lanvalidator:oid! lanacl:aclitem[]",
    },
    Catalog {
        name: "pg_largeobject",
        oid: 2613,
        view: false,
        columns: "loid:oid! pageno:int4! data:bytea!",
    },
    Catalog {
        name: "pg_largeobject_metadata",
        oid: 2995,
        view: false,
        columns: "oid:oid! lomowner:oid! lomacl:aclitem[]",
    },
    Catalog {
        name: "pg_locks",
        oid: 12078,
        view: true,
        columns: "locktype:text database:oid relation:oid page:int4 tuple:int2 virtualxid:text transactionid:xid classid:oid objid:oid objsubid:int2 \
             virtualtransaction:text pid:int4 mode:text granted:bool fastpath:bool waitstart:timestamptz",
    },
    Catalog {
        name: "pg_matviews",
        oid: 12038,
        view: true,
        columns: "schemaname:name matviewname:name matviewowner:name tablespace:name hasindexes:bool ispopulated:bool definition:text",
    },
    Catalog {
        name: "pg_namespace",
        oid: 2615,
        view: false,
        columns: "oid:oid! nspname:name! nspowner:oid! nspacl:aclitem[]",
    },
    Catalog {
        name: "pg_opclass",
        oid: 2616,
        view: false,
        columns: "oid:oid! opcmethod:oid! opcname:name! opcnamespace:oid! opcowner:oid! opcfamily:oid! opcintype:oid! opcdefault:bool! opckeytype:oid!",
    },
    Catalog {
        name: "pg_operator",
        oid: 2617,
        view: false,
        columns: "oid:oid! oprname:name! oprnamespace:oid! oprowner:oid! oprkind:char! oprcanmerge:bool! oprcanhash:bool! oprleft:oid! oprright:oid! \
             oprresult:oid! oprcom:oid! oprnegate:oid! oprcode:regproc! oprrest:regproc! oprjoin:regproc!",
    },
    Catalog {
        name: "pg_opfamily",
        oid: 2753,
        view: false,
        columns: "oid:oid! opfmethod:oid! opfname:name! opfnamespace:oid! opfowner:oid!",
    },
    Catalog {
        name: "pg_parameter_acl",
        oid: 6243,
        view: false,
        columns: "oid:oid! parname:text! paracl:aclitem[]",
    },
    Catalog {
        name: "pg_partitioned_table",
        oid: 3350,
        view: false,
        columns: "partrelid:oid! partstrat:char! partnatts:int2! partdefid:oid! partattrs:int2vector! partclass:oidvector! partcollation:oidvector! \
             partexprs:pg_node_tree",
    },
    Catalog {
        name: "pg_policies",
        oid: 12018,
        view: true,
        columns: "schemaname:name tablename:name policyname:name permissive:text roles:name[] cmd:text qual:text with_check:text",
    },
    Catalog {
        name: "pg_policy",
        oid: 3256,
        view: false,
        columns: "oid:oid! polname:name! polrelid:oid! polcmd:char! polpermissive:bool! polroles:oid[]! polqual:pg_node_tree polwithcheck:pg_node_tree",
    },
    Catalog {
        name: "pg_prepared_statements",
        oid: 12101,
        view: true,
        columns: "name:text statement:text prepare_time:timestamptz parameter_types:regtype[] result_types:regtype[] from_sql:bool generic_plans:int8 \
             custom_plans:int8",
    },
    Catalog {
        name: "pg_prepared_xacts",
        oid: 12096,
        view: true,
        columns: "transaction:xid gid:text prepared:timestamptz owner:name database:name",
    },
    Catalog {
        name: "pg_proc",
        oid: 1255,
        view: false,
        columns: "oid:oid! proname:name! pronamespace:oid! proowner:oid! prolang:oid! procost:float4! prorows:float4! provariadic:oid! prosupport:regproc! \
             prokind:char! prosecdef:bool! proleakproof:bool! proisstrict:bool! proretset:bool! provolatile:char! proparallel:char! pronargs:int2! \
             pronargdefaults:int2! prorettype:oid! proargtypes:oidvector! proallargtypes:oid[] proargmodes:char[] proargnames:text[] \
             proargdefaults:pg_node_tree protrftypes:oid[] prosrc:text! probin:text prosqlbody:pg_node_tree proconfig:text[] proacl:aclitem[]",
    },
    Catalog {
        name: "pg_publication",
        oid: 6104,
        view: false,
        columns: "oid:oid! pubname:name! pubowner:oid! puballtables:bool! puballsequences:bool! pubinsert:bool! pubupdate:bool! pubdelete:bool! \
             pubtruncate:bool! pubviaroot:bool! pubgencols:char!",
    },
    Catalog {
        name: "pg_publication_namespace",
        oid: 6237,
        view: false,
        columns: "oid:oid! pnpubid:oid! pnnspid:oid!",
    },
    Catalog {
        name: "pg_publication_rel",
        oid: 6106,
        view: false,
        columns: "oid:oid! prpubid:oid! prrelid:oid! prexcept:bool! prqual:pg_node_tree prattrs:int2vector",
    },
    Catalog {
        name: "pg_publication_sequences",
        oid: 12073,
        view: true,
        columns: "pubname:name schemaname:name sequencename:name",
    },
    Catalog {
        name: "pg_publication_tables",
        oid: 12068,
        view: true,
        columns: "pubname:name schemaname:name tablename:name attnames:name[] rowfilter:text",
    },
    Catalog {
        name: "pg_range",
        oid: 3541,
        view: false,
        columns: "rngtypid:oid! rngsubtype:oid! rngmultitypid:oid! rngcollation:oid! rngsubopc:oid! rngconstruct2:regproc! rngconstruct3:regproc! \
             rngmltconstruct0:regproc! rngmltconstruct1:regproc! rngmltconstruct2:regproc! rngcanonical:regproc! rngsubdiff:regproc!",
    },
    Catalog {
        name: "pg_replication_origin",
        oid: 6000,
        view: false,
        columns: "roident:oid! roname:text!",
    },
    Catalog {
        name: "pg_replication_origin_status",
        oid: 12379,
        view: true,
        columns: "local_id:oid external_id:text remote_lsn:pg_lsn local_lsn:pg_lsn",
    },
    Catalog {
        name: "pg_replication_slots",
        oid: 12290,
        view: true,
        columns: "slot_name:name plugin:name slot_type:text datoid:oid database:name temporary:bool active:bool active_pid:int4 xmin:xid catalog_xmin:xid \
             restart_lsn:pg_lsn confirmed_flush_lsn:pg_lsn wal_status:text safe_wal_size:int8 two_phase:bool two_phase_at:pg_lsn \
             inactive_since:timestamptz conflicting:bool invalidation_reason:text failover:bool synced:bool slotsync_skip_reason:text",
    },
    Catalog {
        name: "pg_rewrite",
        oid: 2618,
        view: false,
        columns: "oid:oid! rulename:name! ev_class:oid! ev_type:char! ev_enabled:char! is_instead:bool! ev_qual:pg_node_tree! ev_action:pg_node_tree!",
    },
    Catalog {
        name: "pg_roles",
        oid: 12000,
        view: true,
        columns: "rolname:name rolsuper:bool rolinherit:bool rolcreaterole:bool rolcreatedb:bool rolcanlogin:bool rolreplication:bool rolconnlimit:int4 \
             rolpassword:text rolvaliduntil:timestamptz rolbypassrls:bool rolconfig:text[] oid:oid",
    },
    Catalog {
        name: "pg_rules",
        oid: 12023,
        view: true,
        columns: "schemaname:name tablename:name rulename:name definition:text",
    },
    Catalog {
        name: "pg_seclabel",
        oid: 3596,
        view: false,
        columns: "objoid:oid! classoid:oid! objsubid:int4! provider:text! label:text!",
    },
    Catalog {
        name: "pg_seclabels",
        oid: 12105,
        view: true,
        columns: "objoid:oid classoid:oid objsubid:int4 objtype:text objnamespace:oid objname:text provider:text label:text",
    },
    Catalog {
        name: "pg_sequence",
        oid: 2224,
        view: false,
        columns: "seqrelid:oid! seqtypid:oid! seqstart:int8! seqincrement:int8! seqmax:int8! seqmin:int8! seqcache:int8! seqcycle:bool!",
    },
    Catalog {
        name: "pg_sequences",
        oid: 12048,
        view: true,
        columns: "schemaname:name sequencename:name sequenceowner:name data_type:regtype start_value:int8 min_value:int8 max_value:int8 increment_by:int8 \
             cycle:bool cache_size:int8 last_value:int8",
    },
    Catalog {
        name: "pg_settings",
        oid: 12110,
        view: true,
        columns: "name:text setting:text unit:text category:text short_desc:text extra_desc:text context:text vartype:text source:text min_val:text \
             max_val:text enumvals:text[] boot_val:text reset_val:text sourcefile:text sourceline:int4 pending_restart:bool",
    },
    Catalog {
        name: "pg_shadow",
        oid: 12005,
        view: true,
        columns: "usename:name usesysid:oid usecreatedb:bool usesuper:bool userepl:bool usebypassrls:bool passwd:text valuntil:timestamptz useconfig:text[]",
    },
    Catalog {
        name: "pg_shdepend",
        oid: 1214,
        view: false,
        columns: "dbid:oid! classid:oid! objid:oid! objsubid:int4! refclassid:oid! refobjid:oid! deptype:char!",
    },
    Catalog {
        name: "pg_shdescription",
        oid: 2396,
        view: false,
        columns: "objoid:oid! classoid:oid! description:text!",
    },
    Catalog {
        name: "pg_shmem_allocations",
        oid: 12140,
        view: true,
        columns: "name:text off:int8 size:int8 allocated_size:int8",
    },
    Catalog {
        name: "pg_shmem_allocations_numa",
        oid: 12144,
        view: true,
        columns: "name:text numa_node:int4 size:int8",
    },
    Catalog {
        name: "pg_shseclabel",
        oid: 3592,
        view: false,
        columns: "objoid:oid! classoid:oid! provider:text! label:text!",
    },
    Catalog {
        name: "pg_stat_activity",
        oid: 12247,
        view: true,
        columns: "datid:oid datname:name pid:int4 leader_pid:int4 usesysid:oid usename:name application_name:text client_addr:inet client_hostname:text \
             client_port:int4 backend_start:timestamptz xact_start:timestamptz query_start:timestamptz state_change:timestamptz wait_event_type:text \
             wait_event:text state:text backend_xid:xid backend_xmin:xid query_id:int8 query:text backend_type:text",
    },
    Catalog {
        name: "pg_stat_all_indexes",
        oid: 12206,
        view: true,
        columns: "relid:oid indexrelid:oid schemaname:name relname:name indexrelname:name idx_scan:int8 last_idx_scan:timestamptz idx_tup_read:int8 \
             idx_tup_fetch:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_all_tables",
        oid: 12156,
        view: true,
        columns: "relid:oid schemaname:name relname:name seq_scan:int8 last_seq_scan:timestamptz seq_tup_read:int8 idx_scan:int8 last_idx_scan:timestamptz \
             idx_tup_fetch:int8 n_tup_ins:int8 n_tup_upd:int8 n_tup_del:int8 n_tup_hot_upd:int8 n_tup_newpage_upd:int8 n_live_tup:int8 n_dead_tup:int8 \
             n_mod_since_analyze:int8 n_ins_since_vacuum:int8 last_vacuum:timestamptz last_autovacuum:timestamptz last_analyze:timestamptz \
             last_autoanalyze:timestamptz vacuum_count:int8 autovacuum_count:int8 analyze_count:int8 autoanalyze_count:int8 total_vacuum_time:float8 \
             total_autovacuum_time:float8 total_analyze_time:float8 total_autoanalyze_time:float8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_archiver",
        oid: 12319,
        view: true,
        columns: "archived_count:int8 last_archived_wal:text last_archived_time:timestamptz failed_count:int8 last_failed_wal:text \
             last_failed_time:timestamptz stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_autovacuum_scores",
        oid: 12186,
        view: true,
        columns: "relid:oid schemaname:name relname:name score:float8 xid_score:float8 mxid_score:float8 vacuum_score:float8 vacuum_insert_score:float8 \
             analyze_score:float8 do_vacuum:bool do_analyze:bool for_wraparound:bool",
    },
    Catalog {
        name: "pg_stat_bgwriter",
        oid: 12323,
        view: true,
        columns: "buffers_clean:int8 maxwritten_clean:int8 buffers_alloc:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_checkpointer",
        oid: 12327,
        view: true,
        columns: "num_timed:int8 num_requested:int8 num_done:int8 restartpoints_timed:int8 restartpoints_req:int8 restartpoints_done:int8 write_time:float8 \
             sync_time:float8 buffers_written:int8 slru_written:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_database",
        oid: 12300,
        view: true,
        columns: "datid:oid datname:name numbackends:int4 xact_commit:int8 xact_rollback:int8 blks_read:int8 blks_hit:int8 tup_returned:int8 tup_fetched:int8 \
             tup_inserted:int8 tup_updated:int8 tup_deleted:int8 conflicts:int8 temp_files:int8 temp_bytes:int8 deadlocks:int8 checksum_failures:int8 \
             checksum_last_failure:timestamptz blk_read_time:float8 blk_write_time:float8 session_time:float8 active_time:float8 \
             idle_in_transaction_time:float8 sessions:int8 sessions_abandoned:int8 sessions_fatal:int8 sessions_killed:int8 \
             parallel_workers_to_launch:int8 parallel_workers_launched:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_database_conflicts",
        oid: 12305,
        view: true,
        columns: "datid:oid datname:name confl_tablespace:int8 confl_lock:int8 confl_snapshot:int8 confl_bufferpin:int8 confl_deadlock:int8 \
             confl_active_logicalslot:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_gssapi",
        oid: 12286,
        view: true,
        columns: "pid:int4 gss_authenticated:bool principal:text encrypted:bool credentials_delegated:bool",
    },
    Catalog {
        name: "pg_stat_io",
        oid: 12331,
        view: true,
        columns: "backend_type:text object:text context:text reads:int8 read_bytes:numeric read_time:float8 writes:int8 write_bytes:numeric write_time:float8 \
             writebacks:int8 writeback_time:float8 extends:int8 extend_bytes:numeric extend_time:float8 hits:int8 evictions:int8 reuses:int8 fsyncs:int8 \
             fsync_time:float8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_lock",
        oid: 12261,
        view: true,
        columns: "locktype:text waits:int8 wait_time:float8 fastpath_exceeded:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_progress_analyze",
        oid: 12339,
        view: true,
        columns: "pid:int4 datid:oid datname:name relid:oid phase:text sample_blks_total:int8 sample_blks_scanned:int8 ext_stats_total:int8 \
             ext_stats_computed:int8 child_tables_total:int8 child_tables_done:int8 current_child_table_relid:oid delay_time:float8 started_by:text",
    },
    Catalog {
        name: "pg_stat_progress_basebackup",
        oid: 12364,
        view: true,
        columns: "pid:int4 phase:text backup_total:int8 backup_streamed:int8 tablespaces_total:int8 tablespaces_streamed:int8 backup_type:text",
    },
    Catalog {
        name: "pg_stat_progress_cluster",
        oid: 12354,
        view: true,
        columns: "pid:int4 datid:oid datname:name relid:oid command:text phase:text cluster_index_relid:oid heap_tuples_scanned:int8 heap_tuples_written:int8 \
             heap_blks_total:int8 heap_blks_scanned:int8 index_rebuild_count:int8",
    },
    Catalog {
        name: "pg_stat_progress_copy",
        oid: 12369,
        view: true,
        columns: "pid:int4 datid:oid datname:name relid:oid command:text type:text bytes_processed:int8 bytes_total:int8 tuples_processed:int8 \
             tuples_excluded:int8 tuples_skipped:int8",
    },
    Catalog {
        name: "pg_stat_progress_create_index",
        oid: 12359,
        view: true,
        columns: "pid:int4 datid:oid datname:name relid:oid index_relid:oid command:text phase:text lockers_total:int8 lockers_done:int8 \
             current_locker_pid:int8 blocks_total:int8 blocks_done:int8 tuples_total:int8 tuples_done:int8 partitions_total:int8 partitions_done:int8",
    },
    Catalog {
        name: "pg_stat_progress_repack",
        oid: 12349,
        view: true,
        columns: "pid:int4 datid:oid datname:name relid:oid command:text phase:text repack_index_relid:oid heap_tuples_scanned:int8 heap_tuples_inserted:int8 \
             heap_tuples_updated:int8 heap_tuples_deleted:int8 heap_blks_total:int8 heap_blks_scanned:int8 index_rebuild_count:int8",
    },
    Catalog {
        name: "pg_stat_progress_vacuum",
        oid: 12344,
        view: true,
        columns: "pid:int4 datid:oid datname:name relid:oid phase:text heap_blks_total:int8 heap_blks_scanned:int8 heap_blks_vacuumed:int8 \
             index_vacuum_count:int8 max_dead_tuple_bytes:int8 dead_tuple_bytes:int8 num_dead_item_ids:int8 indexes_total:int8 indexes_processed:int8 \
             delay_time:float8 mode:text started_by:text",
    },
    Catalog {
        name: "pg_stat_recovery",
        oid: 12269,
        view: true,
        columns: "promote_triggered:bool last_replayed_read_lsn:pg_lsn last_replayed_end_lsn:pg_lsn last_replayed_tli:int4 replay_end_lsn:pg_lsn \
             replay_end_tli:int4 recovery_last_xact_time:timestamptz current_chunk_start_time:timestamptz pause_state:text",
    },
    Catalog {
        name: "pg_stat_recovery_prefetch",
        oid: 12273,
        view: true,
        columns: "stats_reset:timestamptz prefetch:int8 hit:int8 skip_init:int8 skip_new:int8 skip_fpw:int8 skip_rep:int8 wal_distance:int4 \
             block_distance:int4 io_depth:int4",
    },
    Catalog {
        name: "pg_stat_replication",
        oid: 12252,
        view: true,
        columns: "pid:int4 usesysid:oid usename:name application_name:text client_addr:inet client_hostname:text client_port:int4 backend_start:timestamptz \
             backend_xmin:xid state:text sent_lsn:pg_lsn write_lsn:pg_lsn flush_lsn:pg_lsn replay_lsn:pg_lsn write_lag:interval flush_lag:interval \
             replay_lag:interval sync_priority:int4 sync_state:text reply_time:timestamptz",
    },
    Catalog {
        name: "pg_stat_replication_slots",
        oid: 12295,
        view: true,
        columns: "slot_name:text spill_txns:int8 spill_count:int8 spill_bytes:int8 stream_txns:int8 stream_count:int8 stream_bytes:int8 \
             mem_exceeded_count:int8 total_txns:int8 total_bytes:int8 slotsync_skip_count:int8 slotsync_last_skip:timestamptz stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_slru",
        oid: 12257,
        view: true,
        columns: "name:text blks_zeroed:int8 blks_hit:int8 blks_read:int8 blks_written:int8 blks_exists:int8 flushes:int8 truncates:int8 \
             stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_ssl",
        oid: 12282,
        view: true,
        columns: "pid:int4 ssl:bool version:text cipher:text bits:int4 client_dn:text client_serial:numeric issuer_dn:text",
    },
    Catalog {
        name: "pg_stat_subscription",
        oid: 12277,
        view: true,
        columns: "subid:oid subname:name worker_type:text pid:int4 leader_pid:int4 relid:oid received_lsn:pg_lsn last_msg_send_time:timestamptz \
             last_msg_receipt_time:timestamptz latest_end_lsn:pg_lsn latest_end_time:timestamptz",
    },
    Catalog {
        name: "pg_stat_subscription_stats",
        oid: 12383,
        view: true,
        columns: "subid:oid subname:name apply_error_count:int8 sync_seq_error_count:int8 sync_table_error_count:int8 confl_insert_exists:int8 \
             confl_update_origin_differs:int8 confl_update_exists:int8 confl_update_deleted:int8 confl_update_missing:int8 \
             confl_delete_origin_differs:int8 confl_delete_missing:int8 confl_multiple_unique_conflicts:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_sys_indexes",
        oid: 12211,
        view: true,
        columns: "relid:oid indexrelid:oid schemaname:name relname:name indexrelname:name idx_scan:int8 last_idx_scan:timestamptz idx_tup_read:int8 \
             idx_tup_fetch:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_sys_tables",
        oid: 12166,
        view: true,
        columns: "relid:oid schemaname:name relname:name seq_scan:int8 last_seq_scan:timestamptz seq_tup_read:int8 idx_scan:int8 last_idx_scan:timestamptz \
             idx_tup_fetch:int8 n_tup_ins:int8 n_tup_upd:int8 n_tup_del:int8 n_tup_hot_upd:int8 n_tup_newpage_upd:int8 n_live_tup:int8 n_dead_tup:int8 \
             n_mod_since_analyze:int8 n_ins_since_vacuum:int8 last_vacuum:timestamptz last_autovacuum:timestamptz last_analyze:timestamptz \
             last_autoanalyze:timestamptz vacuum_count:int8 autovacuum_count:int8 analyze_count:int8 autoanalyze_count:int8 total_vacuum_time:float8 \
             total_autovacuum_time:float8 total_analyze_time:float8 total_autoanalyze_time:float8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_user_functions",
        oid: 12309,
        view: true,
        columns: "funcid:oid schemaname:name funcname:name calls:int8 total_time:float8 self_time:float8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_user_indexes",
        oid: 12216,
        view: true,
        columns: "relid:oid indexrelid:oid schemaname:name relname:name indexrelname:name idx_scan:int8 last_idx_scan:timestamptz idx_tup_read:int8 \
             idx_tup_fetch:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_user_tables",
        oid: 12176,
        view: true,
        columns: "relid:oid schemaname:name relname:name seq_scan:int8 last_seq_scan:timestamptz seq_tup_read:int8 idx_scan:int8 last_idx_scan:timestamptz \
             idx_tup_fetch:int8 n_tup_ins:int8 n_tup_upd:int8 n_tup_del:int8 n_tup_hot_upd:int8 n_tup_newpage_upd:int8 n_live_tup:int8 n_dead_tup:int8 \
             n_mod_since_analyze:int8 n_ins_since_vacuum:int8 last_vacuum:timestamptz last_autovacuum:timestamptz last_analyze:timestamptz \
             last_autoanalyze:timestamptz vacuum_count:int8 autovacuum_count:int8 analyze_count:int8 autoanalyze_count:int8 total_vacuum_time:float8 \
             total_autovacuum_time:float8 total_analyze_time:float8 total_autoanalyze_time:float8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_wal",
        oid: 12335,
        view: true,
        columns: "wal_records:int8 wal_fpi:int8 wal_bytes:numeric wal_fpi_bytes:numeric wal_buffers_full:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_stat_wal_receiver",
        oid: 12265,
        view: true,
        columns: "pid:int4 status:text receive_start_lsn:pg_lsn receive_start_tli:int4 written_lsn:pg_lsn flushed_lsn:pg_lsn received_tli:int4 \
             last_msg_send_time:timestamptz last_msg_receipt_time:timestamptz latest_end_lsn:pg_lsn latest_end_time:timestamptz slot_name:text \
             sender_host:text sender_port:int4 conninfo:text",
    },
    Catalog {
        name: "pg_stat_xact_all_tables",
        oid: 12161,
        view: true,
        columns: "relid:oid schemaname:name relname:name seq_scan:int8 seq_tup_read:int8 idx_scan:int8 idx_tup_fetch:int8 n_tup_ins:int8 n_tup_upd:int8 \
             n_tup_del:int8 n_tup_hot_upd:int8 n_tup_newpage_upd:int8",
    },
    Catalog {
        name: "pg_stat_xact_sys_tables",
        oid: 12171,
        view: true,
        columns: "relid:oid schemaname:name relname:name seq_scan:int8 seq_tup_read:int8 idx_scan:int8 idx_tup_fetch:int8 n_tup_ins:int8 n_tup_upd:int8 \
             n_tup_del:int8 n_tup_hot_upd:int8 n_tup_newpage_upd:int8",
    },
    Catalog {
        name: "pg_stat_xact_user_functions",
        oid: 12314,
        view: true,
        columns: "funcid:oid schemaname:name funcname:name calls:int8 total_time:float8 self_time:float8",
    },
    Catalog {
        name: "pg_stat_xact_user_tables",
        oid: 12181,
        view: true,
        columns: "relid:oid schemaname:name relname:name seq_scan:int8 seq_tup_read:int8 idx_scan:int8 idx_tup_fetch:int8 n_tup_ins:int8 n_tup_upd:int8 \
             n_tup_del:int8 n_tup_hot_upd:int8 n_tup_newpage_upd:int8",
    },
    Catalog {
        name: "pg_statio_all_indexes",
        oid: 12221,
        view: true,
        columns: "relid:oid indexrelid:oid schemaname:name relname:name indexrelname:name idx_blks_read:int8 idx_blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_all_sequences",
        oid: 12234,
        view: true,
        columns: "relid:oid schemaname:name relname:name blks_read:int8 blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_all_tables",
        oid: 12191,
        view: true,
        columns: "relid:oid schemaname:name relname:name heap_blks_read:int8 heap_blks_hit:int8 idx_blks_read:int8 idx_blks_hit:int8 toast_blks_read:int8 \
             toast_blks_hit:int8 tidx_blks_read:int8 tidx_blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_sys_indexes",
        oid: 12226,
        view: true,
        columns: "relid:oid indexrelid:oid schemaname:name relname:name indexrelname:name idx_blks_read:int8 idx_blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_sys_sequences",
        oid: 12239,
        view: true,
        columns: "relid:oid schemaname:name relname:name blks_read:int8 blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_sys_tables",
        oid: 12196,
        view: true,
        columns: "relid:oid schemaname:name relname:name heap_blks_read:int8 heap_blks_hit:int8 idx_blks_read:int8 idx_blks_hit:int8 toast_blks_read:int8 \
             toast_blks_hit:int8 tidx_blks_read:int8 tidx_blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_user_indexes",
        oid: 12230,
        view: true,
        columns: "relid:oid indexrelid:oid schemaname:name relname:name indexrelname:name idx_blks_read:int8 idx_blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_user_sequences",
        oid: 12243,
        view: true,
        columns: "relid:oid schemaname:name relname:name blks_read:int8 blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statio_user_tables",
        oid: 12201,
        view: true,
        columns: "relid:oid schemaname:name relname:name heap_blks_read:int8 heap_blks_hit:int8 idx_blks_read:int8 idx_blks_hit:int8 toast_blks_read:int8 \
             toast_blks_hit:int8 tidx_blks_read:int8 tidx_blks_hit:int8 stats_reset:timestamptz",
    },
    Catalog {
        name: "pg_statistic",
        oid: 2619,
        view: false,
        columns: "starelid:oid! staattnum:int2! stainherit:bool! stanullfrac:float4! stawidth:int4! stadistinct:float4! stakind1:int2! stakind2:int2! \
             stakind3:int2! stakind4:int2! stakind5:int2! staop1:oid! staop2:oid! staop3:oid! staop4:oid! staop5:oid! stacoll1:oid! stacoll2:oid! \
             stacoll3:oid! stacoll4:oid! stacoll5:oid! stanumbers1:float4[] stanumbers2:float4[] stanumbers3:float4[] stanumbers4:float4[] \
             stanumbers5:float4[] stavalues1:anyarray stavalues2:anyarray stavalues3:anyarray stavalues4:anyarray stavalues5:anyarray",
    },
    Catalog {
        name: "pg_statistic_ext",
        oid: 3381,
        view: false,
        columns: "oid:oid! stxrelid:oid! stxname:name! stxnamespace:oid! stxowner:oid! stxkeys:int2vector! stxstattarget:int2 stxkind:char[]! \
             stxexprs:pg_node_tree",
    },
    Catalog {
        name: "pg_statistic_ext_data",
        oid: 3429,
        view: false,
        columns: "stxoid:oid! stxdinherit:bool! stxdndistinct:pg_ndistinct stxddependencies:pg_dependencies stxdmcv:pg_mcv_list stxdexpr:pg_statistic[]",
    },
    Catalog {
        name: "pg_stats",
        oid: 12053,
        view: true,
        columns: "schemaname:name tablename:name tableid:oid attname:name attnum:int2 inherited:bool null_frac:float4 avg_width:int4 n_distinct:float4 \
             most_common_vals:anyarray most_common_freqs:float4[] histogram_bounds:anyarray correlation:float4 most_common_elems:anyarray \
             most_common_elem_freqs:float4[] elem_count_histogram:float4[] range_length_histogram:anyarray range_empty_frac:float4 \
             range_bounds_histogram:anyarray",
    },
    Catalog {
        name: "pg_stats_ext",
        oid: 12058,
        view: true,
        columns: "schemaname:name tablename:name tableid:oid statistics_schemaname:name statistics_name:name statistics_id:oid statistics_owner:name \
             attnames:name[] exprs:text[] kinds:char[] inherited:bool n_distinct:pg_ndistinct dependencies:pg_dependencies most_common_vals:text[] \
             most_common_val_nulls:bool[] most_common_freqs:float8[] most_common_base_freqs:float8[]",
    },
    Catalog {
        name: "pg_stats_ext_exprs",
        oid: 12063,
        view: true,
        columns: "schemaname:name tablename:name tableid:oid statistics_schemaname:name statistics_name:name statistics_id:oid statistics_owner:name expr:text \
             inherited:bool null_frac:float4 avg_width:int4 n_distinct:float4 most_common_vals:anyarray most_common_freqs:float4[] \
             histogram_bounds:anyarray correlation:float4 most_common_elems:anyarray most_common_elem_freqs:float4[] elem_count_histogram:float4[] \
             range_length_histogram:anyarray range_empty_frac:float4 range_bounds_histogram:anyarray",
    },
    Catalog {
        name: "pg_subscription",
        oid: 6100,
        view: false,
        columns: "oid:oid! subdbid:oid! subskiplsn:pg_lsn! subname:name! subowner:oid! subenabled:bool! subbinary:bool! substream:char! subtwophasestate:char! \
             subdisableonerr:bool! subpasswordrequired:bool! subrunasowner:bool! subfailover:bool! subretaindeadtuples:bool! submaxretention:int4! \
             subretentionactive:bool! subserver:oid! subconninfo:text subslotname:name subsynccommit:text! subwalrcvtimeout:text! subpublications:text[]! \
             suborigin:text",
    },
    Catalog {
        name: "pg_subscription_rel",
        oid: 6102,
        view: false,
        columns: "srsubid:oid! srrelid:oid! srsubstate:char! srsublsn:pg_lsn",
    },
    Catalog {
        name: "pg_tables",
        oid: 12033,
        view: true,
        columns: "schemaname:name tablename:name tableowner:name tablespace:name hasindexes:bool hasrules:bool hastriggers:bool rowsecurity:bool",
    },
    Catalog {
        name: "pg_tablespace",
        oid: 1213,
        view: false,
        columns: "oid:oid! spcname:name! spcowner:oid! spcacl:aclitem[] spcoptions:text[]",
    },
    Catalog {
        name: "pg_timezone_abbrevs",
        oid: 12128,
        view: true,
        columns: "abbrev:text utc_offset:interval is_dst:bool",
    },
    Catalog {
        name: "pg_timezone_names",
        oid: 12132,
        view: true,
        columns: "name:text abbrev:text utc_offset:interval is_dst:bool",
    },
    Catalog {
        name: "pg_transform",
        oid: 3576,
        view: false,
        columns: "oid:oid! trftype:oid! trflang:oid! trffromsql:regproc! trftosql:regproc!",
    },
    Catalog {
        name: "pg_trigger",
        oid: 2620,
        view: false,
        columns: "oid:oid! tgrelid:oid! tgparentid:oid! tgname:name! tgfoid:oid! tgtype:int2! tgenabled:char! tgisinternal:bool! tgconstrrelid:oid! \
             tgconstrindid:oid! tgconstraint:oid! tgdeferrable:bool! tginitdeferred:bool! tgnargs:int2! tgattr:int2vector! tgargs:bytea! \
             tgqual:pg_node_tree tgoldtable:name tgnewtable:name",
    },
    Catalog {
        name: "pg_ts_config",
        oid: 3602,
        view: false,
        columns: "oid:oid! cfgname:name! cfgnamespace:oid! cfgowner:oid! cfgparser:oid!",
    },
    Catalog {
        name: "pg_ts_config_map",
        oid: 3603,
        view: false,
        columns: "mapcfg:oid! maptokentype:int4! mapseqno:int4! mapdict:oid!",
    },
    Catalog {
        name: "pg_ts_dict",
        oid: 3600,
        view: false,
        columns: "oid:oid! dictname:name! dictnamespace:oid! dictowner:oid! dicttemplate:oid! dictinitoption:text",
    },
    Catalog {
        name: "pg_ts_parser",
        oid: 3601,
        view: false,
        columns: "oid:oid! prsname:name! prsnamespace:oid! prsstart:regproc! prstoken:regproc! prsend:regproc! prsheadline:regproc! prslextype:regproc!",
    },
    Catalog {
        name: "pg_ts_template",
        oid: 3764,
        view: false,
        columns: "oid:oid! tmplname:name! tmplnamespace:oid! tmplinit:regproc! tmpllexize:regproc!",
    },
    Catalog {
        name: "pg_type",
        oid: 1247,
        view: false,
        columns: "oid:oid! typname:name! typnamespace:oid! typowner:oid! typlen:int2! typbyval:bool! typtype:char! typcategory:char! typispreferred:bool! \
             typisdefined:bool! typdelim:char! typrelid:oid! typsubscript:regproc! typelem:oid! typarray:oid! typinput:regproc! typoutput:regproc! \
             typreceive:regproc! typsend:regproc! typmodin:regproc! typmodout:regproc! typanalyze:regproc! typalign:char! typstorage:char! \
             typnotnull:bool! typbasetype:oid! typtypmod:int4! typndims:int4! typcollation:oid! typdefaultbin:pg_node_tree typdefault:text \
             typacl:aclitem[]",
    },
    Catalog {
        name: "pg_user",
        oid: 12014,
        view: true,
        columns: "usename:name usesysid:oid usecreatedb:bool usesuper:bool userepl:bool usebypassrls:bool passwd:text valuntil:timestamptz useconfig:text[]",
    },
    Catalog {
        name: "pg_user_mapping",
        oid: 1418,
        view: false,
        columns: "oid:oid! umuser:oid! umserver:oid! umoptions:text[]",
    },
    Catalog {
        name: "pg_user_mappings",
        oid: 12374,
        view: true,
        columns: "umid:oid srvid:oid srvname:name umuser:oid usename:name umoptions:text[]",
    },
    Catalog {
        name: "pg_views",
        oid: 12028,
        view: true,
        columns: "schemaname:name viewname:name viewowner:name definition:text",
    },
    Catalog {
        name: "pg_wait_events",
        oid: 12388,
        view: true,
        columns: "type:text name:text description:text",
    },
];
