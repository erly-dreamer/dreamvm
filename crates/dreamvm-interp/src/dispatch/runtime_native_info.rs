//! Selected runtime support for `dreamvm:native_info/0,1`.
//!
//! Native process observations arrive through ordered owner replies. The
//! exact VM CodeService joins canonical import and NIF metadata. Completed
//! immutable pages and PID lenses survive destination retries without scans
//! or reads from a replaced process-state authority.
//!
//! Unknown process memory and resource attribution use the atom `unknown`.

use erly_symbols::Atom;

const NATIVE_INFO_PAGE: usize = 256;
const CONT_TAG: &str = "$dreamvm_native_info_cont";

/// State-free names and stability tiers used by dispatch and surface tooling.
pub(crate) const INTERCEPTS: &[(&str, u32, &str)] = &[
    ("native_info", 0, "experimental"),
    ("native_info", 1, "experimental"),
];

fn native_home(type_name: &str) -> &'static str {
    match type_name {
        "fiber" => "scheduler",
        _ => "host_runtime",
    }
}

/// Ready caller build and the operation-observed work charged at settlement.
#[cfg(feature = "term-heap-kernel-migration")]
pub struct SelectedNativeInfoBuild {
    /// Allocation-complete semantic result plan, retaining any continuation.
    pub plan: dreamvm_term::PreparedTermBuildPlan,
    /// Extra reductions, before the active scheduler policy multiplier.
    pub extra_reductions: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoPage {
    rows: Vec<(dreamvm_term::Pid, Atom)>,
    continuation: Option<(dreamvm_term::ResourceRef, usize)>,
    reductions: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeInfoPage {
    fn capture(
        snapshot: &dreamvm_resources::Resource<
            dreamvm_process::process_bif::SelectedNativeInfoSnapshot,
        >,
        offset: usize,
        visited: Option<u32>,
    ) -> Result<Self, dreamvm_bif_traits::ExceptionSpec> {
        use dreamvm_bif_traits::ExceptionSpec;
        snapshot
            .with_value(|snapshot_value| {
                let rows = snapshot_value.rows();
                let end = offset.saturating_add(NATIVE_INFO_PAGE).min(rows.len());
                let page = rows.get(offset..end).unwrap_or(&[]);
                let mut copied = Vec::new();
                copied
                    .try_reserve_exact(page.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                copied.extend(page.iter().cloned());
                Ok(Self {
                    rows: copied,
                    continuation: (end < rows.len()).then(|| (snapshot.as_resource_ref(), end)),
                    reductions: visited
                        .unwrap_or_else(|| u32::try_from(page.len()).unwrap_or(u32::MAX)),
                })
            })
            .map_err(|_| ExceptionSpec::Badarg)?
    }

    fn write(
        &self,
        builder: &mut dreamvm_term::TermBuilder<'_>,
    ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        let mut list = builder.nil()?;
        for (pid, kind) in self.rows.iter().rev() {
            let pid = builder.pid(pid.clone())?;
            let kind = builder.atom(kind.clone())?;
            let entry = builder.tuple(&[pid, kind])?;
            list = builder.cons(entry, list)?;
        }
        let continuation = match &self.continuation {
            None => builder.atom(Atom::known("$end_of_natives"))?,
            Some((resource, offset)) => {
                let tag = builder.atom(Atom::known(CONT_TAG))?;
                let resource = builder.resource(resource.clone())?;
                let offset = builder.small(
                    i64::try_from(*offset)
                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Capacity)?,
                )?;
                builder.tuple(&[tag, resource, offset])?
            }
        };
        let result = builder.tuple(&[list, continuation])?;
        builder.select_result(result)
    }
}

/// Prepare one immutable page without another resident scan.
///
/// # Errors
/// Returns `badarg` for a closed snapshot, `system_limit` for allocation or
/// capacity refusal, and a runtime failure for an invalid build invariant.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn prepare_selected_native_info_page(
    snapshot: &dreamvm_resources::Resource<
        dreamvm_process::process_bif::SelectedNativeInfoSnapshot,
    >,
    offset: usize,
    visited: Option<u32>,
) -> Result<SelectedNativeInfoBuild, dreamvm_bif_traits::ExceptionSpec> {
    let page = SelectedNativeInfoPage::capture(snapshot, offset, visited)?;
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _roots| page.write(builder))
        .map_err(|rejection| match rejection {
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity => {
                dreamvm_bif_traits::ExceptionSpec::SystemLimit
            }
            _ => dreamvm_bif_traits::ExceptionSpec::RustPanic,
        })?;
    Ok(SelectedNativeInfoBuild {
        plan,
        extra_reductions: page.reductions,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoPageResume {
    page: std::sync::Arc<SelectedNativeInfoPage>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for SelectedNativeInfoPageResume {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let page = self.page.clone();
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            page.write(builder)
        })
    }
}

/// Retain a completed page through caller destination refusals without rescans.
///
/// Operation-observed work is charged once by the existing completion wrapper.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn resume_selected_native_info_page(
    snapshot: dreamvm_resources::Resource<dreamvm_process::process_bif::SelectedNativeInfoSnapshot>,
    offset: usize,
    visited: Option<u32>,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    use dreamvm_bif_traits::ExceptionSpec;
    let (recipe, reductions): (Box<dyn dreamvm_error::ResumeRecipe + Send>, u32) =
        match SelectedNativeInfoPage::capture(&snapshot, offset, visited) {
            Ok(page) => {
                let reductions = page.reductions;
                (
                    Box::new(SelectedNativeInfoPageResume {
                        page: std::sync::Arc::new(page),
                    }),
                    reductions,
                )
            }
            Err(error) => {
                let reason = match error {
                    ExceptionSpec::Badarg => "badarg",
                    ExceptionSpec::SystemLimit => "system_limit",
                    _ => unreachable!("page capture has no build-invariant failure"),
                };
                (
                    dreamvm_error::resume::raise_build(
                        dreamvm_error::Class::Error,
                        move |builder| {
                            let value = builder.atom(Atom::known(reason))?;
                            builder.select_result(value)
                        },
                    ),
                    visited.unwrap_or(0),
                )
            }
        };
    dreamvm_error::resume::with_reductions(recipe, reductions)
}

/// Node metadata read by the exact VM code service for one native PID lens.
///
/// The strings name registrations owned by that service. This immutable DTO
/// retains the observation through caller destination allocation retries.
#[cfg(feature = "term-heap-kernel-migration")]
pub struct SelectedNativeInfoMetadata {
    /// Dangling native imports, in registry order.
    pub dangling_imports: Vec<(&'static str, &'static str, u32)>,
    /// Observed NIF packages, sorted for deterministic diagnostics.
    pub nif_interceptions: Vec<&'static str>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoLens {
    resident: Option<dreamvm_process::NativeResidentSnapshot>,
    metadata: SelectedNativeInfoMetadata,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn diagnostic_binary<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    text: &str,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(text.len())
        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
    bytes.extend_from_slice(text.as_bytes());
    builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeInfoLens {
    fn write(
        &self,
        builder: &mut dreamvm_term::TermBuilder<'_>,
    ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        let Some(resident) = &self.resident else {
            let value = builder.atom(Atom::known("undefined"))?;
            return builder.select_result(value);
        };
        let ty = resident.type_name.as_str();
        let type_value = builder.atom(resident.type_name.clone())?;
        let home = builder.atom(Atom::known(native_home(ty)))?;
        let pending = builder.atom(Atom::known(resident.pending))?;
        let unknown = builder.atom(Atom::known("unknown"))?;
        let crate_name = match ty {
            "fiber" => Some("dreamvm-fiber"),
            "gen_server" | "supervisor" | "async" | "thread" | "net_kernel" | "erpc"
            | "file_server" | "device_driver" | "io_server" | "code_server" | "global" => {
                Some("dreamvm-host-runtime")
            }
            _ => None,
        };
        let crate_value = if let Some(name) = crate_name {
            let name = diagnostic_binary(builder, name)?;
            let version = diagnostic_binary(builder, env!("CARGO_PKG_VERSION"))?;
            let mut fields = [
                (Atom::known("name"), name),
                (Atom::known("version"), version),
            ];
            fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            builder.ordered_atom_map(&fields)?
        } else {
            unknown
        };
        let mut dangling = builder.nil()?;
        for (module, function, arity) in self.metadata.dangling_imports.iter().rev() {
            let module = diagnostic_binary(builder, module)?;
            let function = diagnostic_binary(builder, function)?;
            let arity = builder.small(i64::from(*arity))?;
            let mut fields = [
                (Atom::known("module"), module),
                (Atom::known("function"), function),
                (Atom::known("arity"), arity),
            ];
            fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let entry = builder.ordered_atom_map(&fields)?;
            dangling = builder.cons(entry, dangling)?;
        }
        let mut interceptions = builder.nil()?;
        for name in self.metadata.nif_interceptions.iter().rev() {
            let name = diagnostic_binary(builder, name)?;
            interceptions = builder.cons(name, interceptions)?;
        }
        let mut fields = [
            (Atom::known("type"), type_value),
            (Atom::known("home"), home),
            (Atom::known("crate"), crate_value),
            (Atom::known("rust_memory"), unknown),
            (Atom::known("pending"), pending),
            (Atom::known("resources"), unknown),
            (Atom::known("dangling_imports"), dangling),
            (Atom::known("nif_interceptions"), interceptions),
        ];
        fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let value = builder.ordered_atom_map(&fields)?;
        builder.select_result(value)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoLensResume {
    lens: std::sync::Arc<SelectedNativeInfoLens>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for SelectedNativeInfoLensResume {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let lens = self.lens.clone();
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            lens.write(builder)
        })
    }
}

/// Return one completed native PID observation without rereading its owners.
///
/// An absent native snapshot returns `undefined`. Node metadata work is charged
/// once, before the existing destination retry mechanism starts.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn resume_selected_native_info_lens(
    resident: Option<dreamvm_process::NativeResidentSnapshot>,
    metadata: SelectedNativeInfoMetadata,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    let reductions = u32::try_from(metadata.dangling_imports.len())
        .unwrap_or(u32::MAX)
        .saturating_add(u32::try_from(metadata.nif_interceptions.len()).unwrap_or(u32::MAX));
    let lens = std::sync::Arc::new(SelectedNativeInfoLens { resident, metadata });
    dreamvm_error::resume::with_reductions(
        Box::new(SelectedNativeInfoLensResume { lens }),
        reductions,
    )
}
