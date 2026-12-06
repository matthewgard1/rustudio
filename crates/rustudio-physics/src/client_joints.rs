//! Assemblies a client builds for itself (a game's display models: Place A's
//! lobby crew is a server-made avatar cloned into the client's menu scene,
//! its root anchored and moved by script). Studio's client simulates those;
//! here each frame places their parts from their joints, outward from the
//! anchored part: Part1 = Part0 · C0 · Transform · C1⁻¹ (and the inverse
//! when the anchored side is Part1). Parts the server also has are left
//! alone: server physics and replication own them.
//!
//! WeldConstraint and RigidConstraint hold their parts too (one assembly in
//! Studio): a WeldConstraint keeps the offset its parts had when it is first
//! seen here, a RigidConstraint Attachment0 · Attachment1⁻¹. Without them a
//! Laser Tag view model's Trim pieces, welded to its animated Body, stayed in
//! the rest pose while the Body swung through Reload.

use std::collections::VecDeque;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{Instance, Ustr};
use rustudio_core::ukey;

use rustudio_core::doc::{self, Document};
use rustudio_core::math::Xform;

/// Joint classes that hold two parts by C0 / C1.
const JOINTS: [&str; 8] = ["Motor6D", "Weld", "Motor", "ManualWeld", "Snap", "Glue", "ManualGlue", "AnimationConstraint"];
/// Rigid constraints without C0 / C1 (see the module note).
const RIGID: [&str; 2] = ["WeldConstraint", "RigidConstraint"];

fn joint_class(class: &str) -> bool {
    JOINTS.contains(&class) || RIGID.contains(&class)
}

/// Edges are linked from each endpoint, in the rig's joint order, so a
/// traversal visits only the edges incident to the part it is posing.
struct RigEdge {
    parts: [Ref; 2],
    frames: [Xform; 2],
    next: [usize; 2],
}

#[derive(Default)]
struct RigPoseScratch {
    edges: Vec<RigEdge>,
    placed: rustc_hash::FxHashSet<Ref>,
    queue: VecDeque<(Ref, Xform)>,
    /// The rigs a frame's marks reached (`rig_marks`).
    hit: Vec<Ref>,
    writes: Vec<(Ref, Xform)>,
    /// Per write: from a rig kept as posed (RUSTUDIO_CJ_CHECK only).
    kept: Vec<bool>,
}

/// RUSTUDIO_CJ_CHECK=1: rigs kept as posed are posed anyway and every part
/// that would have moved is counted (`cj_check_moved`) and printed; the
/// kept rigs' writes are still not applied.
fn check_kept() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_CJ_CHECK").is_some())
}

#[derive(Default)]
pub struct ClientJoints {
    doc_id: u64,
    /// The client-only joints under Workspace, kept up to date from the
    /// document's journal (a full scan of Place B's 116k instances on every
    /// tree change was 3 ms a frame).
    joints: HashSet<Ref>,
    /// Root parts of animated rigs (a Humanoid's HumanoidRootPart, an
    /// AnimationController model's PrimaryPart) the server owns, found
    /// every 60 frames.
    rigs: Vec<Ref>,
    frame: u64,
    /// WeldConstraint → (Part0, Part1, Part0⁻¹ · Part1 when first seen).
    welds: HashMap<Ref, (Ref, Ref, Xform)>,
    /// Each posed rig's model → its joints (descendant order), kept until
    /// a tree change inside the model; and each listed joint → its model.
    /// (Walking 230 NPC models' descendants every frame was ~4 M
    /// instructions on the NPC test place.)
    rig_joints: rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    joint_rig: rustc_hash::FxHashMap<Ref, Ref>,
    pose_scratch: RigPoseScratch,
    /// Rigs whose parts hold the pose `pose_rigs` last computed for them
    /// (model → root it was posed from, …): nothing it read has changed
    /// since, so posing them again would only find every part where it is. A large test place
    /// had ~1,400 rig joints re-read every frame for ~240 parts that moved.
    posed: rustc_hash::FxHashMap<Ref, Posed>,
    /// Everything a posed rig's pose was read from (its root, joints, their
    /// parts and attachments) → the (rig, pose) that read it; a journal mark
    /// on any of them poses those rigs again. An entry whose pose is no
    /// longer the rig's in `posed` is stale and skipped: dropping a rig
    /// leaves its entries (removing them walked every list it was in, long
    /// ones too: ~5 % of a large game's gameplay thread), and they are swept
    /// once they outnumber the live ones.
    read_by: rustc_hash::FxHashMap<Ref, Vec<(Ref, u64)>>,
    /// Entries in `read_by`, and how many of them are live.
    read_entries: usize,
    read_live: usize,
    last_pose: u64,
    /// Each rig's reads as its last tracked pose registered them in
    /// `read_by` (once each, in joint order), with that pose's number. A rig posed
    /// again with the same reads (most re-poses: a Transform changed, not a
    /// joint's parts) takes that number back: its entries are live again,
    /// with nothing pushed. A rig dirtied every few frames re-pushed its
    /// ~5 reads per joint each time, and the stale entries were swept
    /// over the whole map: a third of the rig posing in a large lobby.
    /// Dropped by a sweep (it removes the entries of poses not live).
    last_reads: rustc_hash::FxHashMap<Ref, (u64, Vec<Ref>)>,
    /// `rig_controllers` as last walked, and whether a tree change since
    /// then had a Humanoid / AnimationController in it.
    controllers: Vec<Ref>,
    controllers_dirty: bool,
    /// Per rig: whether its reads are tracked (`posed`), and how often it was
    /// dirty again by its next pose. A rig animating every frame (a test place's
    /// NPCs) gains nothing from tracking and pays for it; after a few dirty
    /// poses in a row it is posed untracked (every frame, as before) for a
    /// while, then tried again.
    tracks: rustc_hash::FxHashMap<Ref, RigTrack>,
    /// Camera position used to distance-LOD distant animated NPC rigs
    /// (`wasm32` or multi-window clients whose 3D scene is rendered from the
    /// server DataModel).
    cam_pos: Option<glam::Vec3>,
    /// Distance-LOD mode: `0` = off (full rate), `1` = focused multi-window /
    /// wasm32 (full within 100 studs, 1/4 at 100..220, 1/8 beyond), `2` =
    /// unfocused multi-window background client (1/2 within 80 studs, 1/6 beyond).
    lod_mode: u8,
    /// Rigs that have been posed at least once (so LOD never leaves a distant rig in T-pose).
    posed_once: HashSet<Ref>,
    /// Joints and parts read by `solve_rest`: when no journal mark touches any
    /// of these (and no tree mark arrives), `solve_rest` is an O(1) no-op.
    rest_reads: HashSet<Ref>,
    rest_solved: bool,
    /// `solve_rest`'s joints as everything but their Transforms left them,
    /// in the order a rebuild would list them, and the pieces they join
    /// (parts joined to each other): kept until a tree change or a write to
    /// a joint that changes which parts it joins. A part's CFrame or a
    /// joint's Transform places that piece again; a joint's C0 or C1 reads
    /// that joint's frames again and places its piece. (A game's display
    /// cars: ~430 client joints, placed twice a frame because one car's
    /// wheels turned.)
    rest_static: Option<RestStatic>,
    /// Each rig's joints the same way (model → them), and what each rig's
    /// were read from → (model, how a mark on it matters). Animated rigs
    /// change only their Transforms: posing one read every joint's parts,
    /// C0 and C1 again (~600 joints a frame in a busy lobby).
    rig_static: rustc_hash::FxHashMap<Ref, RigStatic>,
    static_by: rustc_hash::FxHashMap<Ref, Vec<(Ref, StaticRead)>>,
}

/// A joint's members a pose reads afresh (`joint_transform`), or doesn't
/// read: a write to any other one can change its parts or frames.
fn posed_member(key: Ustr) -> bool {
    key == ukey!("Transform") || key == ukey!("CurrentAngle") || key == ukey!("DesiredAngle") || key == ukey!("MaxVelocity")
}

/// How a mark on something a `RigStatic` read matters: any write (an
/// attachment or a Bone between it and its part), any write but a pose
/// (`posed_member`) to a joint, or only a tree change (a part: its CFrame
/// isn't read, only its being there).
#[derive(Clone, Copy, PartialEq, Debug)]
enum StaticRead {
    Any,
    Joint,
    Part,
}

struct StaticEdge {
    joint: Ref,
    parts: [Ref; 2],
    c0: Xform,
    c1: Xform,
    next: [usize; 2],
}

/// A rig's joints without their Transforms (`pose_rigs_with`): its edges
/// (C0 and C1 of each joint with parts, linked from each endpoint) and the
/// reads a tracked pose registers, built from `root` in joint order exactly
/// as a pose reading everything would.
struct RigStatic {
    root: Ref,
    joints: usize,
    edges: Vec<StaticEdge>,
    heads: rustc_hash::FxHashMap<Ref, usize>,
    /// Root first, then each joint's reads, once each.
    reads: Vec<Ref>,
    /// What it was read from (`static_by`).
    keys: Vec<(Ref, StaticRead)>,
}

/// `solve_rest`'s joints without their Transforms: per joint with parts,
/// (joint, Part0, Part1, C0, C1, held through attachments), in the order
/// a full re-read lists them, and each part's joints; and the pieces they
/// make: each joint's edge, each part's and edge's piece, and each piece's
/// parts in `by_part`'s order (a piece placed alone is placed as when
/// every piece is: nothing joins it to another).
struct RestStatic {
    edges: Vec<(Ref, Ref, Ref, Xform, Xform, bool)>,
    by_part: HashMap<Ref, Vec<usize>>,
    joints: usize,
    edge_of: HashMap<Ref, usize>,
    part_piece: HashMap<Ref, u32>,
    edge_piece: Vec<u32>,
    piece_parts: Vec<Vec<Ref>>,
}

#[derive(Clone, Copy)]
struct Posed {
    root: Ref,
    /// Its `read_by` entries carry this number.
    pose: u64,
    /// How many entries it has there.
    reads: usize,
}

#[derive(Default, Clone, Copy)]
struct RigTrack {
    tracked: bool,
    dirty_streak: u8,
    untracked_until: u64,
}

fn is_joint(cd: &Document, r: Ref) -> bool {
    cd.dom
        .get_by_ref(r)
        .is_some_and(|i| joint_class(i.class.as_str()))
}

fn compose(a: &Xform, b: &Xform) -> Xform {
    Xform {
        pos: a.apply(b.pos),
        rot: a.rot * b.rot,
    }
}

fn cframe(d: &Document, r: Ref, k: Ustr) -> Option<Xform> {
    cframe_for(d.dom.get_by_ref(r)?, k)
}

fn cframe_for(i: &Instance, k: Ustr) -> Option<Xform> {
    match i.properties.get(&k) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    }
}

fn part_ref(d: &Document, j: Ref, k: Ustr) -> Option<Ref> {
    match d.dom.get_by_ref(j)?.properties.get(&k) {
        Some(Variant::Ref(r)) if r.is_some() && d.dom.get_by_ref(*r).is_some() => Some(*r),
        _ => None,
    }
}

fn anchored(d: &Document, p: Ref) -> bool {
    matches!(d.prop_key(p, ukey!("Anchored")), Some(Variant::Bool(true)))
}

/// Resolves an Attachment or Bone (including nested Attachments/Bones) to its
/// owning BasePart and frame in that part's local space.
fn attachment_in_part(cd: &Document, a: Ref) -> Option<(Ref, Xform)> {
    rustudio_core::attachment::in_part(cd, a, true)
}

fn is_identity(xf: &Xform) -> bool {
    xf.pos.length_squared() < 1e-12 && xf.rot.abs_diff_eq(glam::Mat3::IDENTITY, 1e-6)
}

/// Joint's Transform, falling back to `CurrentAngle` (rotation around local Z)
/// for `Motor` / `Motor6D` when `Transform` is identity.
fn joint_transform(joint: &Instance, ident: Xform) -> Xform {
    let t = cframe_for(joint, ukey!("Transform")).unwrap_or(ident);
    if matches!(joint.class.as_str(), "Motor" | "Motor6D") && is_identity(&t) {
        let angle = match joint.properties.get(&ukey!("CurrentAngle")) {
            Some(Variant::Float32(v)) if v.is_finite() => *v,
            Some(Variant::Float64(v)) if v.is_finite() => *v as f32,
            _ => 0.0,
        };
        if angle != 0.0 {
            return Xform { pos: glam::Vec3::ZERO, rot: glam::Mat3::from_rotation_z(angle) };
        }
    }
    t
}

fn is_rig_or_joint_mark(m: &doc::Mark) -> bool {
    match *m {
        doc::Mark::Tree(_) => true,
        doc::Mark::Prop(_, k) => matches!(
            k.as_str(),
            "CFrame"
                | "Transform"
                | "CurrentAngle"
                | "C0"
                | "C1"
                | "Part0"
                | "Part1"
                | "Attachment0"
                | "Attachment1"
                | "Enabled"
                | "Anchored"
                | "PrimaryPart"
        ),
    }
}

impl ClientJoints {
    pub fn set_camera_pos(&mut self, pos: glam::Vec3) {
        self.cam_pos = Some(pos);
    }

    /// Configures distance-LOD for server-owned rigs (`0` = off, `1` = focused
    /// multi-window client, `2` = unfocused background multi-window client).
    pub fn set_lod_mode(&mut self, mode: u8) {
        self.lod_mode = mode;
    }

    /// Places the client-only parts of `cd` (the client's DataModel) from
    /// their joints. `c2s` maps client instances the server also has.
    pub fn solve(&mut self, cd: &mut Document, c2s: &rustudio_core::RefMap) {
        // (Read first: pose_rigs keeps its rigs' joint lists by it. Its own
        // writes are CFrames, which only matter here as tree changes.)
        let marks = cd.marks_for(doc::Reader::ClientJoints);
        // Fast path: when called a second time in the same frame (e.g.
        // `p6d_client_joints` after `p6b_lua`) and no joint/rig/CFrame/tree
        // property changed since the last solve, skip re-posing untracked rigs.
        if let doc::Marks::Some(ref list) = marks {
            if cd.id == self.doc_id
                && self.frame > 0
                && !self.controllers_dirty
                && self.rest_solved
                && !list.iter().any(is_rig_or_joint_mark)
            {
                return;
            }
        }
        {
            let _s = rustudio_core::bench::scope("cj_rig_marks");
            self.note_rig_trees(cd, &marks);
            self.rig_marks(cd, &marks);
        }
        {
            let _s = rustudio_core::bench::scope("cj_pose_rigs");
            self.pose_rigs_with(cd, |root, _model| c2s.contains_key(&root));
        }
        {
            let _s = rustudio_core::bench::scope("cj_solve_rest");
            self.solve_rest(cd, c2s, marks);
        }
        // What this solve wrote is its own output, not news to it: only the
        // CFrames of the parts it placed (no tree changes), all already in
        // the poses it keeps (`posed`).
        cd.discard_marks_for(doc::Reader::ClientJoints);
    }

    /// Server-side rigs that physics / NPC humanoids do not pose themselves
    /// (AnimationController rigs and anchored Humanoid rigs): places their
    /// unanchored limbs from Motor6D / AnimationConstraint Transforms so
    /// server scripts read the animated Part.CFrames just like Studio.
    pub fn solve_server_rigs(
        &mut self,
        doc: &mut Document,
        skip_models: &rustc_hash::FxHashSet<Ref>,
    ) {
        let marks = doc.marks_for(doc::Reader::ServerJoints);
        self.note_rig_trees(doc, &marks);
        self.rig_marks(doc, &marks);
        self.pose_rigs_with(doc, |_root, model| !skip_models.contains(&model));
        self.doc_id = doc.id;
        doc.discard_marks_for(doc::Reader::ServerJoints);
    }

    fn note_rig_trees(&mut self, cd: &Document, marks: &doc::Marks) {
        if self.controllers_dirty {
            return;
        }
        match marks {
            doc::Marks::Some(list) => {
                for m in list {
                    if let doc::Mark::Tree(t) = *m {
                        // (A removed subtree is read from limbo.)
                        if cd.subtree(t).into_iter().any(|r| cd.class_any(r).is_some_and(|c| is_rig_controller(c.as_str()))) {
                            self.controllers_dirty = true;
                            return;
                        }
                    }
                }
            }
            doc::Marks::All => self.controllers_dirty = true,
        }
    }

    /// Drops a posed rig: its next frame poses it again. (Its `read_by`
    /// entries go stale.)
    fn unpose(&mut self, model: Ref) {
        if let Some(p) = self.posed.remove(&model) {
            self.read_live -= p.reads;
        }
    }

    /// Whether a `read_by` entry is the rig's current pose.
    fn live(posed: &rustc_hash::FxHashMap<Ref, Posed>, (model, pose): (Ref, u64)) -> bool {
        posed.get(&model).is_some_and(|p| p.pose == pose)
    }

    fn solve_rest(&mut self, cd: &mut Document, c2s: &rustudio_core::RefMap, marks: doc::Marks) {
        let ws = cd.find_child(cd.dom.root_ref(), "Workspace");
        // Under Workspace, or under a WorldModel (a ViewportFrame's world:
        // Studio solves joints and plays animations there, not elsewhere
        // in a ViewportFrame).
        let in_world = |cd: &Document, r: Ref| {
            let mut cur = r;
            while let Some(i) = cd.dom.get_by_ref(cur) {
                if Some(cur) == ws || i.class == "WorldModel" {
                    return true;
                }
                cur = i.parent();
            }
            false
        };
        let wanted = |cd: &Document, r: Ref| !c2s.contains_key(&r) && is_joint(cd, r) && in_world(cd, r);
        let mut rest_dirty = !self.rest_solved;
        // (whether the joints' structure may have changed: `rest_static`;
        // the kept structure's pieces to place again, and the joints whose
        // frames to read again)
        let mut structure = false;
        let mut pieces: Vec<u32> = Vec::new();
        let mut reframe: Vec<Ref> = Vec::new();
        match marks {
            doc::Marks::Some(marks) if cd.id == self.doc_id => {
                for m in marks {
                    match m {
                        doc::Mark::Tree(t) => {
                            rest_dirty = true;
                            structure = true;
                            for r in cd.subtree(t) {
                                if wanted(cd, r) {
                                    self.joints.insert(r);
                                } else {
                                    self.joints.remove(&r);
                                }
                            }
                        }
                        doc::Mark::Prop(r, key) => {
                            if structure || !self.rest_reads.contains(&r) {
                                continue;
                            }
                            // (no kept structure: `rest_reads` is empty)
                            let Some(st) = self.rest_static.as_ref() else { continue };
                            if self.joints.contains(&r) {
                                match st.edge_of.get(&r) {
                                    Some(&i) => {
                                        if !posed_member(key) {
                                            reframe.push(r);
                                        }
                                        pieces.push(st.edge_piece[i]);
                                    }
                                    // (a joint joining no two parts: only
                                    // a write that can join them matters)
                                    None if !posed_member(key) => {
                                        rest_dirty = true;
                                        structure = true;
                                    }
                                    None => {}
                                }
                            } else {
                                match st.part_piece.get(&r) {
                                    Some(&p) => pieces.push(p),
                                    None => rest_dirty = true,
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                rest_dirty = true;
                structure = true;
                self.doc_id = cd.id;
                self.joints = cd
                    .dom
                    .descendants_of(cd.dom.root_ref())
                    .filter(|i| joint_class(i.class.as_str()))
                    .map(|i| i.referent())
                    .filter(|r| wanted(cd, *r))
                    .collect();
            }
        }
        if structure {
            self.rest_static = None;
        }
        if self.welds.len() > self.joints.len() * 2 + 64 {
            self.welds.retain(|j, _| cd.dom.get_by_ref(*j).is_some());
        }
        if self.joints.is_empty() {
            self.rest_reads.clear();
            self.rest_static = None;
            self.rest_solved = true;
            return;
        }
        if !rest_dirty && pieces.is_empty() {
            return;
        }
        let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
        pieces.sort_unstable();
        pieces.dedup();
        // The kept structure, while the joints written other than their
        // pose and the attachment-held joints of the pieces placed (whose
        // frames are read through attachments: not in `rest_reads`) still
        // join the same parts; else listed again, and everything placed.
        let mut st = match self.rest_static.take() {
            Some(mut st) => {
                let only = (!rest_dirty).then_some(pieces.as_slice());
                if self.reframe_rest(cd, &mut st, &reframe) && self.refresh_rest_attachments(cd, &mut st, only) {
                    st
                } else {
                    rest_dirty = true;
                    self.rest_structure(cd)
                }
            }
            None => {
                rest_dirty = true;
                self.rest_structure(cd)
            }
        };
        // (whether edge `i` is in a piece placed)
        let placing = |all: bool, st: &RestStatic, i: usize| all || pieces.binary_search(&st.edge_piece[i]).is_ok();
        // (part0, part1, C0 · Transform, C1) of the pieces placed (the
        // others' are not read); a kept joint gone without a tree change
        // reaching here lists them again (a listing has only joints that
        // are there).
        let edges: Vec<(Ref, Ref, Xform, Xform)> = loop {
            let all = rest_dirty;
            let posed: Option<Vec<_>> = st
                .edges
                .iter()
                .enumerate()
                .map(|(i, &(j, p0, p1, c0, c1, _))| {
                    if !placing(all, &st, i) {
                        return Some((p0, p1, c0, c1));
                    }
                    let joint = cd.dom.get_by_ref(j)?;
                    Some((p0, p1, compose(&c0, &joint_transform(joint, ident)), c1))
                })
                .collect();
            match posed {
                Some(e) => break e,
                None => {
                    rest_dirty = true;
                    st = self.rest_structure(cd);
                }
            }
        };
        let posed_joints = if rest_dirty { st.joints } else { (0..st.edges.len()).filter(|&i| placing(false, &st, i)).count() };
        rustudio_core::bench::add("cj_joints", 0.0, posed_joints as u64);
        let by_part = &st.by_part;
        self.rest_solved = true;
        // Outward from each anchored part, and from each part the server
        // has (its place comes from the server's simulation and
        // replication; a client-only part welded to it rides along, as a
        // massless part welded into a server assembly does in Studio: a
        // game's aura clones and FakeHead accessories welded to the
        // character's limbs from a client script). Parts with neither in
        // their assembly would fall in Studio and are left where they are.
        // (`by_part` is the map a rebuild would make, in the same order;
        // a piece placed alone visits its parts in the order it would
        // among all of them.)
        let mut placed: HashMap<Ref, Xform> = HashMap::default();
        let mut queue: VecDeque<Ref> = VecDeque::new();
        let seeds: Box<dyn Iterator<Item = &Ref>> = if rest_dirty {
            Box::new(by_part.keys())
        } else {
            Box::new(pieces.iter().flat_map(|&p| st.piece_parts[p as usize].iter()))
        };
        for &p in seeds {
            if anchored(cd, p) || c2s.contains_key(&p) {
                if let Some(xf) = cframe(cd, p, ukey!("CFrame")) {
                    placed.insert(p, xf);
                    queue.push_back(p);
                }
            }
        }
        let mut moved: HashSet<Ref> = HashSet::default();
        while let Some(p) = queue.pop_front() {
            let at = placed[&p];
            for &i in by_part.get(&p).map(|v| v.as_slice()).unwrap_or(&[]) {
                let (p0, p1, c0t, c1) = edges[i];
                let (other, xf) = if p == p0 {
                    (p1, compose(&compose(&at, &c0t), &c1.inverse()))
                } else {
                    (p0, compose(&compose(&at, &c1), &c0t.inverse()))
                };
                if placed.contains_key(&other) || anchored(cd, other) || c2s.contains_key(&other) {
                    continue;
                }
                placed.insert(other, xf);
                queue.push_back(other);
                moved.insert(other);
            }
        }
        self.rest_static = Some(st);
        for p in moved {
            let xf = placed[&p];
            let old = cframe(cd, p, ukey!("CFrame"));
            let same = old.is_some_and(|o| {
                (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5)
            });
            if same {
                continue;
            }
            if let Some(inst) = cd.dom.get_by_ref_mut(p) {
                inst.properties
                    .insert(ukey!("CFrame"), Variant::CFrame(xf.to_cframe()));
            }
            cd.mark_prop(p, ukey!("CFrame"));
        }
    }

    /// Lists `solve_rest`'s joints with parts as a full re-read would: in
    /// `joints` order, with `rest_reads` (each joint, and the parts of each
    /// joint that has frames).
    fn rest_structure(&mut self, cd: &Document) -> RestStatic {
        self.rest_reads.clear();
        let mut st = RestStatic {
            edges: Vec::new(),
            by_part: HashMap::default(),
            joints: self.joints.len(),
            edge_of: HashMap::default(),
            part_piece: HashMap::default(),
            edge_piece: Vec::new(),
            piece_parts: Vec::new(),
        };
        let joints: Vec<Ref> = self.joints.iter().copied().collect();
        for j in joints {
            self.rest_reads.insert(j);
            let Some(joint) = cd.dom.get_by_ref(j) else { continue };
            let Some((p0, p1, c0, c1)) = self.frames(cd, joint) else {
                continue;
            };
            self.rest_reads.insert(p0);
            self.rest_reads.insert(p1);
            let is_part = |r: Ref| {
                cd.dom
                    .get_by_ref(r)
                    .is_some_and(|i| doc::is_a(&i.class, "BasePart"))
            };
            if p0 == p1 || !is_part(p0) || !is_part(p1) {
                continue;
            }
            let i = st.edges.len();
            let through_attachments = matches!(joint.class.as_str(), "AnimationConstraint" | "RigidConstraint");
            st.edges.push((j, p0, p1, c0, c1, through_attachments));
            st.edge_of.insert(j, i);
            st.by_part.entry(p0).or_default().push(i);
            st.by_part.entry(p1).or_default().push(i);
        }
        // The pieces: parts joined to each other.
        let mut stack: Vec<Ref> = Vec::new();
        for &start in st.by_part.keys() {
            if st.part_piece.contains_key(&start) {
                continue;
            }
            let piece = st.piece_parts.len() as u32;
            st.piece_parts.push(Vec::new());
            st.part_piece.insert(start, piece);
            stack.push(start);
            while let Some(p) = stack.pop() {
                for &i in &st.by_part[&p] {
                    let (_, p0, p1, ..) = st.edges[i];
                    for other in [p0, p1] {
                        if !st.part_piece.contains_key(&other) {
                            st.part_piece.insert(other, piece);
                            stack.push(other);
                        }
                    }
                }
            }
        }
        for &p in st.by_part.keys() {
            st.piece_parts[st.part_piece[&p] as usize].push(p);
        }
        st.edge_piece = st.edges.iter().map(|e| st.part_piece[&e.1]).collect();
        st
    }

    /// A kept listing's joints written other than their pose read their
    /// frames again (C0, C1); false when one no longer joins the same two
    /// parts (its Part0 or Part1, Enabled).
    fn reframe_rest(&mut self, cd: &Document, st: &mut RestStatic, joints: &[Ref]) -> bool {
        for j in joints {
            let Some(&i) = st.edge_of.get(j) else { return false };
            let Some(joint) = cd.dom.get_by_ref(*j) else { return false };
            let e = &mut st.edges[i];
            match self.frames(cd, joint) {
                Some((p0, p1, c0, c1)) if (p0, p1) == (e.1, e.2) => (e.3, e.4) = (c0, c1),
                _ => return false,
            }
        }
        true
    }

    /// A kept listing's joints held through attachments, in the pieces
    /// `only` lists (sorted) or all, read their frames again (an
    /// attachment's CFrame, a Bone's Transform between it and its part);
    /// false when one no longer joins the same two parts.
    fn refresh_rest_attachments(&mut self, cd: &Document, st: &mut RestStatic, only: Option<&[u32]>) -> bool {
        let RestStatic { edges, edge_piece, .. } = st;
        for (e, piece) in edges.iter_mut().zip(edge_piece.iter()).filter(|(e, _)| e.5) {
            if only.is_some_and(|o| o.binary_search(piece).is_err()) {
                continue;
            }
            let Some(joint) = cd.dom.get_by_ref(e.0) else { return false };
            match self.frames(cd, joint) {
                Some((p0, p1, c0, c1)) if (p0, p1) == (e.1, e.2) => (e.3, e.4) = (c0, c1),
                _ => return false,
            }
        }
        true
    }
}

impl ClientJoints {
    /// A joint's (Part0, Part1, C0, C1), or None when it is off or not
    /// between two parts.
    fn frames(&mut self, cd: &Document, joint: &Instance) -> Option<(Ref, Ref, Xform, Xform)> {
        let class = joint.class;
        let j = joint.referent();
        if !RIGID.contains(&class.as_str()) {
            let enabled = ukey!("Enabled");
            let disabled = match joint.properties.get(&enabled) {
                Some(v) => matches!(v, Variant::Bool(false)),
                None => matches!(cd.prop_key(j, enabled), Some(Variant::Bool(false))),
            };
            if disabled {
                return None;
            }
            if class == "AnimationConstraint" {
                if let (Some(a0), Some(a1)) = (part_ref(cd, j, ukey!("Attachment0")), part_ref(cd, j, ukey!("Attachment1"))) {
                    let ((p0, c0), (p1, c1)) = (attachment_in_part(cd, a0)?, attachment_in_part(cd, a1)?);
                    return Some((p0, p1, c0, c1));
                }
            }
            return rustudio_core::body::joint_frames_for(cd, joint);
        }
        if !rustudio_core::body::joint_enabled(cd, j) {
            return None;
        }
        let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
        if class == "RigidConstraint" {
            let (a0, a1) = (part_ref(cd, j, ukey!("Attachment0"))?, part_ref(cd, j, ukey!("Attachment1"))?);
            let ((p0, c0), (p1, c1)) = (attachment_in_part(cd, a0)?, attachment_in_part(cd, a1)?);
            return Some((p0, p1, c0, c1));
        }
        let (p0, p1) = rustudio_core::body::joint_parts(cd, j)?;
        match self.welds.get(&j) {
            Some(&(a, b, rel)) if a == p0 && b == p1 => Some((p0, p1, rel, ident)),
            _ => {
                let rel = compose(&cframe(cd, p0, ukey!("CFrame"))?.inverse(), &cframe(cd, p1, ukey!("CFrame"))?);
                self.welds.insert(j, (p0, p1, rel));
                Some((p0, p1, rel, ident))
            }
        }
    }

    /// Drops the joint lists of rigs a tree change reached: something added
    /// or moved under the model (its ancestors), or a listed joint (or an
    /// ancestor of one) taken out or moved; and the `RigStatic`s a mark
    /// reached.
    fn rig_marks(&mut self, cd: &Document, marks: &doc::Marks) {
        let list = match marks {
            doc::Marks::Some(m) if cd.id == self.doc_id => m,
            _ => {
                self.rig_joints.clear();
                self.joint_rig.clear();
                self.posed.clear();
                self.posed_once.clear();
                self.read_by.clear();
                self.last_reads.clear();
                self.rig_static.clear();
                self.static_by.clear();
                (self.read_entries, self.read_live) = (0, 0);
                return;
            }
        };
        if self.rig_joints.is_empty() {
            return;
        }
        if !self.posed.is_empty() {
            let mut hit = std::mem::take(&mut self.pose_scratch.hit);
            for m in list {
                let (doc::Mark::Prop(r, _) | doc::Mark::Tree(r)) = *m;
                if let Some(entries) = self.read_by.get(&r) {
                    let posed = &self.posed;
                    hit.extend(entries.iter().filter(|e| Self::live(posed, **e)).map(|e| e.0));
                }
            }
            for model in hit.drain(..) {
                self.unpose(model);
            }
            self.pose_scratch.hit = hit;
        }
        let drop_rig = |me: &mut Self, model: Ref| {
            me.unpose(model);
            me.drop_static(model);
            if let Some(js) = me.rig_joints.remove(&model) {
                for j in js {
                    me.joint_rig.remove(&j);
                }
            }
        };
        let mut stale = std::mem::take(&mut self.pose_scratch.hit);
        for m in list {
            match *m {
                doc::Mark::Prop(r, key) => {
                    if let Some(entries) = self.static_by.get(&r) {
                        stale.extend(entries.iter().filter(|e| match e.1 {
                            StaticRead::Any => true,
                            StaticRead::Joint => !posed_member(key),
                            StaticRead::Part => false,
                        }).map(|e| e.0));
                    }
                }
                doc::Mark::Tree(t) => {
                    let mut cur = t;
                    while let Some(i) = cd.dom.get_by_ref(cur) {
                        if self.rig_joints.contains_key(&cur) {
                            drop_rig(self, cur);
                        }
                        cur = i.parent();
                    }
                    for r in cd.subtree(t) {
                        if let Some(model) = self.joint_rig.get(&r).copied() {
                            drop_rig(self, model);
                        }
                        if let Some(entries) = self.static_by.get(&r) {
                            stale.extend(entries.iter().map(|e| e.0));
                        }
                    }
                }
            }
        }
        for model in stale.drain(..) {
            self.drop_static(model);
        }
        self.pose_scratch.hit = stale;
        if self.rig_joints.len() > self.rigs.len() * 2 + 64 {
            let live: HashSet<Ref> = self.rigs.iter().filter_map(|r| cd.dom.get_by_ref(*r).map(|i| i.parent())).collect();
            let gone: Vec<Ref> = self.rig_joints.keys().copied().filter(|m| !live.contains(m)).collect();
            for m in gone {
                drop_rig(self, m);
            }
        }
    }

    /// Forgets a rig's `RigStatic` and what it was read from.
    fn drop_static(&mut self, model: Ref) {
        let Some(st) = self.rig_static.remove(&model) else { return };
        for (r, _) in st.keys {
            if let Some(entries) = self.static_by.get_mut(&r) {
                entries.retain(|e| e.0 != model);
                if entries.is_empty() {
                    self.static_by.remove(&r);
                }
            }
        }
    }

    /// A rig's `RigStatic`, read from `root` and its joints as a pose that
    /// reads everything would (the same edges, links and reads, in order).
    fn rig_structure(&mut self, cd: &Document, root: Ref, joints: &[Ref]) -> RigStatic {
        let mut st = RigStatic {
            root,
            joints: joints.len(),
            edges: Vec::new(),
            heads: rustc_hash::FxHashMap::default(),
            reads: vec![root],
            keys: Vec::new(),
        };
        for &j in joints {
            st.reads.push(j);
            st.keys.push((j, StaticRead::Joint));
            let Some(joint) = cd.dom.get_by_ref(j) else { continue };
            for k in [ukey!("Part0"), ukey!("Part1"), ukey!("Attachment0"), ukey!("Attachment1")] {
                if let Some(Variant::Ref(r)) = joint.properties.get(&k) {
                    if r.is_some() {
                        let through = k == ukey!("Attachment0") || k == ukey!("Attachment1");
                        st.reads.push(*r);
                        st.keys.push((*r, if through { StaticRead::Any } else { StaticRead::Part }));
                        // Track ancestor Attachments / Bones up to the owning BasePart.
                        if through {
                            let mut cur = cd.dom.get_by_ref(*r).map(|i| i.parent());
                            while let Some(anc) = cur.filter(|x| x.is_some()) {
                                let Some(ai) = cd.dom.get_by_ref(anc) else { break };
                                if doc::is_a(&ai.class, "BasePart") {
                                    break;
                                }
                                st.reads.push(anc);
                                st.keys.push((anc, StaticRead::Any));
                                cur = Some(ai.parent());
                            }
                        }
                    }
                }
            }
            let Some((p0, p1, c0, c1)) = self.frames(cd, joint) else {
                continue;
            };
            st.reads.extend([p0, p1]);
            st.keys.extend([(p0, StaticRead::Part), (p1, StaticRead::Part)]);
            st.edges.push(StaticEdge { joint: j, parts: [p0, p1], c0, c1, next: [usize::MAX; 2] });
        }
        for (edge_index, edge) in st.edges.iter_mut().enumerate().rev() {
            // Encoding the side in the link also handles joints authored
            // in reverse order. Keep one link for a self-joint.
            for side in 0..=usize::from(edge.parts[0] != edge.parts[1]) {
                edge.next[side] = st.heads.insert(edge.parts[side], edge_index * 2 + side).unwrap_or(usize::MAX);
            }
        }
        // Once each: a part is read by every joint at it (a torso by
        // several). In joint order, so the same rig reading the same
        // parts lists them alike (`last_reads`).
        let mut seen = HashSet::default();
        st.reads.retain(|r| seen.insert(*r));
        st
    }

    /// `rig_structure` for a rig, with what it read registered (`static_by`).
    fn new_rig_structure(&mut self, cd: &Document, model: Ref, root: Ref) -> RigStatic {
        let joints = self.rig_joints.get(&model).cloned().unwrap_or_default();
        let st = self.rig_structure(cd, root, &joints);
        for &(r, kind) in &st.keys {
            let entries = self.static_by.entry(r).or_default();
            if !entries.contains(&(model, kind)) {
                entries.push((model, kind));
            }
        }
        st
    }
}

/// Whether two `RigStatic`s are the same structure (RUSTUDIO_CJ_CHECK).
fn same_structure(a: &RigStatic, b: &RigStatic) -> bool {
    a.root == b.root
        && a.joints == b.joints
        && a.reads == b.reads
        && a.heads == b.heads
        && a.edges.len() == b.edges.len()
        && a.edges.iter().zip(&b.edges).all(|(x, y)| {
            x.joint == y.joint
                && x.parts == y.parts
                && x.next == y.next
                && x.c0.pos == y.c0.pos
                && x.c0.rot == y.c0.rot
                && x.c1.pos == y.c1.pos
                && x.c1.rot == y.c1.rot
        })
}

impl ClientJoints {
    /// Server-owned rigs as the client sees them: each frame its own
    /// simulation poses them from their Motor6D.Transform (what the
    /// Animator wrote, replicated), outward from the root part the server
    /// moves. Studio animates NPCs on every peer; without this a server
    /// NPC's limbs stayed in the rest pose on the client.
    fn pose_rigs_with(&mut self, cd: &mut Document, include_rig: impl Fn(Ref, Ref) -> bool) {
        if self.controllers_dirty || self.frame % 60 == 0 || cd.id != self.doc_id {
            // The controllers in document order move only by a tree change
            // that has one in it (`note_rig_trees`); otherwise only the roots
            // are looked up again (a full walk of a large test place's client Workspace
            // every 60 frames was ~2% of the Play step).
            if self.controllers_dirty || cd.id != self.doc_id {
                self.controllers = rig_controllers(cd);
                self.controllers_dirty = false;
            } else if check_kept() {
                let live: Vec<Ref> = self.controllers.iter().copied().filter(|c| cd.dom.get_by_ref(*c).is_some()).collect();
                if live != rig_controllers(cd) {
                    rustudio_core::bench::add("cj_check_controllers", 0.0, 1);
                    eprintln!("CJ_CHECK rig controllers differ from a walk at frame {}", self.frame);
                }
            }
            self.rigs = rig_roots(cd, &self.controllers);
            if self.tracks.len() > self.rigs.len() * 2 + 64 {
                self.tracks.clear();
            }
        }
        self.frame += 1;
        let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
        let mut scratch = std::mem::take(&mut self.pose_scratch);
        let rigs = std::mem::take(&mut self.rigs);
        let (mut kept_count, mut joint_count) = (0u64, 0u64);
        let check = check_kept();
        for (rig_idx, &root) in rigs.iter().enumerate() {
            let Some(model) = cd.dom.get_by_ref(root).map(|i| i.parent()) else {
                continue;
            };
            if !include_rig(root, model) {
                continue;
            }
            // (A root left unparented when its character was destroyed:
            // the rig list is refreshed only every 60 frames.)
            if cd.dom.get_by_ref(model).is_none() {
                continue;
            }
            let Some(at) = cframe(cd, root, ukey!("CFrame")) else { continue };
            // Distance-LOD distant animated NPC rigs on `wasm32` and on
            // multi-window clients (whose 3D meshes are rendered from the
            // server DataModel) so distant mobs don't pose + replicate hundreds
            // of DOM CFrames into every client every frame.
            let lod = if cfg!(target_arch = "wasm32") {
                self.lod_mode.max(1)
            } else {
                self.lod_mode
            };
            if lod > 0 {
                if let Some(cam) = self.cam_pos {
                    if self.posed_once.contains(&model) {
                        let d2 = (at.pos - cam).length_squared();
                        let stride: u64 = if lod >= 2 {
                            if d2 > 80.0 * 80.0 { 6 } else { 2 }
                        } else if d2 > 220.0 * 220.0 {
                            8
                        } else if d2 > 100.0 * 100.0 {
                            4
                        } else {
                            1
                        };
                        if stride > 1 && (self.frame + rig_idx as u64) % stride != 0 {
                            continue;
                        }
                    } else {
                        self.posed_once.insert(model);
                    }
                }
            }
            let kept = self.posed.get(&model).map(|p| p.root) == Some(root);
            if kept {
                kept_count += 1;
                if let Some(t) = self.tracks.get_mut(&model) {
                    t.dirty_streak = 0;
                }
                if !check {
                    continue;
                }
            } else {
                self.unpose(model);
            }
            let track = !kept && {
                let frame = self.frame;
                let t = self.tracks.entry(model).or_default();
                if frame < t.untracked_until {
                    false
                } else {
                    if t.tracked {
                        t.dirty_streak = t.dirty_streak.saturating_add(1);
                    }
                    if t.dirty_streak >= 4 {
                        // Stagger expiry across rigs so animating NPCs don't
                        // re-track and trigger a full `read_by` sweep on one frame.
                        *t = RigTrack {
                            tracked: false,
                            dirty_streak: 0,
                            untracked_until: frame + 64 + (rig_idx as u64 % 32),
                        };
                        false
                    } else {
                        t.tracked = true;
                        true
                    }
                }
            };
            if !self.rig_joints.contains_key(&model) {
                let list: Vec<Ref> = cd
                    .dom
                    .descendants_of(model)
                    .filter(|i| joint_class(i.class.as_str()))
                    .map(|i| i.referent())
                    .collect();
                for &j in &list {
                    self.joint_rig.insert(j, model);
                }
                self.rig_joints.insert(model, list);
            }
            // Its joints without their Transforms, as kept (`RigStatic`)
            // or read now; then the Transforms. A kept joint gone without a
            // tree change reaching here reads them all again.
            let mut st = match self.rig_static.remove(&model) {
                Some(st) if st.root == root => {
                    if check {
                        let joints = self.rig_joints[&model].clone();
                        let fresh = self.rig_structure(cd, root, &joints);
                        if !same_structure(&st, &fresh) {
                            rustudio_core::bench::add("cj_check_static", 0.0, 1);
                            let name = cd.dom.get_by_ref(model).map(|i| i.name.clone()).unwrap_or_default();
                            eprintln!("CJ_CHECK kept joints of rig {name} {model:?} differ from a fresh read at frame {}", self.frame);
                        }
                    }
                    st
                }
                old => {
                    if let Some(old) = old {
                        self.rig_static.insert(model, old);
                        self.drop_static(model);
                    }
                    self.new_rig_structure(cd, model, root)
                }
            };
            scratch.edges.clear();
            for e in &st.edges {
                let Some(joint) = cd.dom.get_by_ref(e.joint) else {
                    scratch.edges.clear();
                    break;
                };
                let t = joint_transform(joint, ident);
                scratch.edges.push(RigEdge { parts: e.parts, frames: [compose(&e.c0, &t), e.c1], next: e.next });
            }
            if scratch.edges.len() != st.edges.len() {
                self.rig_static.insert(model, st);
                self.drop_static(model);
                st = self.new_rig_structure(cd, model, root);
                scratch.edges.clear();
                scratch.edges.extend(st.edges.iter().map(|e| {
                    let t = cd.dom.get_by_ref(e.joint).map_or(ident, |joint| joint_transform(joint, ident));
                    RigEdge { parts: e.parts, frames: [compose(&e.c0, &t), e.c1], next: e.next }
                }));
            }
            joint_count += st.joints as u64;
            if track {
                let reads = &st.reads;
                let revived = match self.last_reads.get(&model) {
                    Some((pose, last)) if last == reads => Some(*pose),
                    _ => None,
                };
                let pose = match revived {
                    // Its entries are still in `read_by` (no sweep since:
                    // a sweep drops `last_reads` of rigs not posed).
                    Some(pose) => pose,
                    None => {
                        self.last_pose += 1;
                        let pose = self.last_pose;
                        for &r in reads.iter() {
                            self.read_by.entry(r).or_default().push((model, pose));
                        }
                        self.read_entries += reads.len();
                        match self.last_reads.get_mut(&model) {
                            Some(e) => {
                                e.0 = pose;
                                e.1.clear();
                                e.1.extend_from_slice(reads);
                            }
                            None => {
                                self.last_reads.insert(model, (pose, reads.clone()));
                            }
                        }
                        pose
                    }
                };
                self.read_live += reads.len();
                if let Some(old) = self.posed.insert(model, Posed { root, pose, reads: reads.len() }) {
                    self.read_live -= old.reads;
                }
                if self.read_entries > self.read_live * 2 + 1024 {
                    let posed = &self.posed;
                    self.read_by.retain(|_, v| {
                        v.retain(|e| Self::live(posed, *e));
                        !v.is_empty()
                    });
                    self.last_reads.retain(|m, (pose, _)| Self::live(posed, (*m, *pose)));
                    self.read_entries = self.read_live;
                }
            }
            scratch.placed.clear();
            scratch.placed.insert(root);
            scratch.queue.push_back((root, at));
            while let Some((p, at)) = scratch.queue.pop_front() {
                let mut link = *st.heads.get(&p).unwrap_or(&usize::MAX);
                while link != usize::MAX {
                    let edge = &scratch.edges[link / 2];
                    let side = link % 2;
                    link = edge.next[side];
                    let other_side = 1 - side;
                    let other = edge.parts[other_side];
                    // Anchored parts stay anchored for the whole read-only
                    // traversal, so an already tested endpoint needs no revisit.
                    if !scratch.placed.insert(other) || anchored(cd, other) {
                        continue;
                    }
                    let xf = compose(&compose(&at, &edge.frames[side]), &edge.frames[other_side].inverse());
                    scratch.queue.push_back((other, xf));
                    scratch.writes.push((other, xf));
                    if check {
                        scratch.kept.push(kept);
                    }
                }
            }
            self.rig_static.insert(model, st);
        }
        rustudio_core::bench::add("cj_rigs_kept", 0.0, kept_count);
        rustudio_core::bench::add("cj_rig_joints", 0.0, joint_count);
        rustudio_core::bench::add("cj_rig_writes", 0.0, scratch.writes.len() as u64);
        let mut kept = std::mem::take(&mut scratch.kept).into_iter();
        for (p, xf) in scratch.writes.drain(..) {
            let cframe = ukey!("CFrame");
            let part = cd.dom.get_by_ref_mut(p);
            let same = part.as_deref().and_then(|i| cframe_for(i, cframe)).is_some_and(|o| {
                (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5)
            });
            if check && kept.next() == Some(true) {
                if !same {
                    rustudio_core::bench::add("cj_check_moved", 0.0, 1);
                    let name = cd.dom.get_by_ref(p).map(|i| i.name.clone()).unwrap_or_default();
                    eprintln!("CJ_CHECK kept rig part would move: {name} {p:?} frame {}", self.frame);
                }
                continue;
            }
            if same {
                continue;
            }
            if let Some(inst) = part {
                inst.properties.insert(cframe, Variant::CFrame(xf.to_cframe()));
            }
            cd.mark_prop(p, cframe);
        }
        self.pose_scratch = scratch;
        self.rigs = rigs;
    }
}

/// Root parts of the animated rigs under Workspace.
fn find_rigs(cd: &Document) -> Vec<Ref> {
    rig_roots(cd, &rig_controllers(cd))
}

fn is_rig_controller(class: &str) -> bool {
    class == "Humanoid" || class == "AnimationController"
}

/// The Humanoids and AnimationControllers under Workspace, in document order.
fn rig_controllers(cd: &Document) -> Vec<Ref> {
    let Some(ws) = cd.find_child(cd.dom.root_ref(), "Workspace") else {
        return Vec::new();
    };
    cd.dom.descendants_of(ws).filter(|i| is_rig_controller(i.class.as_str())).map(|i| i.referent()).collect()
}

/// Each controller's rig root (its model's HumanoidRootPart child, else the
/// model's PrimaryPart), once each, in the controllers' order.
fn rig_roots(cd: &Document, controllers: &[Ref]) -> Vec<Ref> {
    let mut out = Vec::new();
    for &c in controllers {
        let Some(i) = cd.dom.get_by_ref(c) else { continue };
        let model = i.parent();
        let root = cd.find_named(model, "HumanoidRootPart").filter(|r| {
            cd.dom.get_by_ref(*r).is_some_and(|p| p.parent() == model)
        });
        let root = root.or_else(|| part_ref(cd, model, ukey!("PrimaryPart")));
        if let Some(r) = root {
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::{ustr, InstanceBuilder};

    fn at(x: f32, y: f32, z: f32) -> CFrame {
        CFrame::new(Vector3::new(x, y, z), Matrix3::identity())
    }

    /// A Laser Tag view model: anchored Root → Motor6D (animated) → Body,
    /// with a Trim held to Body by a WeldConstraint and a Sight by a
    /// RigidConstraint. Both follow Body's animated pose.
    #[test]
    fn rigid_constraints_follow_an_animated_part() {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(0.0, 10.0, 0.0)),
        );
        let body = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 10.0, -1.0)));
        let trim = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 11.0, -1.0)));
        let sight = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        // Transform: 90° about X, so Body's +Y (where Trim sits) turns to +Z.
        let quarter = CFrame::new(
            Vector3::new(0.0, 0.0, 0.0),
            Matrix3 { x: Vector3::new(1.0, 0.0, 0.0), y: Vector3::new(0.0, 0.0, -1.0), z: Vector3::new(0.0, 1.0, 0.0) },
        );
        d.dom.insert(
            body,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", root)
                .with_property("Part1", body)
                .with_property("C0", at(0.0, 0.0, -1.0))
                .with_property("C1", at(0.0, 0.0, 0.0))
                .with_property("Transform", quarter),
        );
        d.dom.insert(
            trim,
            InstanceBuilder::new("WeldConstraint").with_property("Part0", body).with_property("Part1", trim),
        );
        let a0 = d.dom.insert(body, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 2.0, 0.0)));
        let a1 = d.dom.insert(sight, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 0.0, 0.0)));
        d.dom.insert(
            sight,
            InstanceBuilder::new("RigidConstraint").with_property("Attachment0", a0).with_property("Attachment1", a1),
        );
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &Default::default());
        let pos = |p| cframe(&d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(body) - Vec3::new(0.0, 10.0, -1.0)).length() < 1e-4, "{:?}", pos(body));
        // Body's local +Y is world +Z after the quarter turn.
        assert!((pos(trim) - Vec3::new(0.0, 10.0, 0.0)).length() < 1e-4, "{:?}", pos(trim));
        assert!((pos(sight) - Vec3::new(0.0, 10.0, 1.0)).length() < 1e-4, "{:?}", pos(sight));
    }

    #[test]
    fn replicated_rig_follows_joint_transform_changes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let limb = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            limb,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", limb)
                .with_property("Part1", root)
                .with_property("Transform", at(-1.0, 0.0, 0.0)),
        );
        let replicated = [root, limb, joint].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut joints = ClientJoints::default();
        joints.solve(&mut d, &replicated);
        assert_eq!(cframe(&d, limb, ukey!("CFrame")).unwrap().pos, Vec3::new(1.0, 5.0, 0.0));

        d.dom.get_by_ref_mut(joint).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(at(-2.0, 0.0, 0.0)));
        d.mark_prop(joint, ustr("Transform"));
        joints.solve(&mut d, &replicated);
        assert_eq!(cframe(&d, limb, ukey!("CFrame")).unwrap().pos, Vec3::new(2.0, 5.0, 0.0));
    }

    /// A rig posed again with the same reads (a Transform changed) takes its
    /// last pose's `read_by` entries back instead of pushing new ones, and
    /// the next change to one of them still poses it again.
    #[test]
    fn reposed_rig_reuses_its_reads() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let limb = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            limb,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", limb)
                .with_property("Part1", root)
                .with_property("Transform", at(-1.0, 0.0, 0.0)),
        );
        let replicated = [root, limb, joint].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut joints = ClientJoints::default();
        joints.solve(&mut d, &replicated);
        let entries = joints.read_entries;
        assert!(entries > 0);
        // (Four dirty poses in a row pose a rig untracked for a while: three
        // changes stay tracked.)
        for x in [2.0, 3.0, 4.0] {
            d.dom.get_by_ref_mut(joint).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(at(-x, 0.0, 0.0)));
            d.mark_prop(joint, ustr("Transform"));
            joints.solve(&mut d, &replicated);
            assert_eq!(cframe(&d, limb, ukey!("CFrame")).unwrap().pos, Vec3::new(x, 5.0, 0.0));
            assert_eq!(joints.read_entries, entries, "no new entries for the same reads");
            assert_eq!(joints.read_live, entries);
        }
    }

    /// A client script's aura part, welded to the character's (server-owned,
    /// unanchored) limb from a folder outside the character: it rides with
    /// the limb as the server moves it, like a massless part welded into a
    /// server assembly in Studio. The limb itself is never moved.
    #[test]
    fn client_parts_welded_to_a_server_part_ride_with_it() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let character = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let limb = d.dom.insert(character, InstanceBuilder::new("Part").with_property("CFrame", at(5.0, 3.0, 0.0)));
        let vfx = d.dom.insert(ws, InstanceBuilder::new("Folder"));
        let aura = d.dom.insert(vfx, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        d.dom.insert(
            aura,
            InstanceBuilder::new("Weld")
                .with_property("Part0", limb)
                .with_property("Part1", aura)
                .with_property("C0", at(0.0, 2.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0)),
        );
        let replicated: rustudio_core::RefMap = [(character, character), (limb, limb)].into_iter().collect();
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &replicated);
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, aura) - Vec3::new(5.0, 5.0, 0.0)).length() < 1e-4, "{:?}", pos(&d, aura));
        assert_eq!(pos(&d, limb), Vec3::new(5.0, 3.0, 0.0));
        // The server moved the limb (replication wrote its CFrame).
        d.dom.get_by_ref_mut(limb).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(25.0, 3.0, -4.0)));
        d.mark_prop(limb, ustr("CFrame"));
        cj.solve(&mut d, &replicated);
        assert!((pos(&d, aura) - Vec3::new(25.0, 5.0, -4.0)).length() < 1e-4, "{:?}", pos(&d, aura));
    }

    /// Two client-made pieces (an anchored root and a part welded to it,
    /// as a game's display cars): moving one root places that piece again
    /// and leaves the other as it is; a joint's C0 places its own piece;
    /// a weld that joins the two pieces is followed at once.
    #[test]
    fn only_the_changed_piece_is_placed_again() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let piece = |d: &mut Document, x: f32| {
            let root = d.dom.insert(ws, InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(x, 0.0, 0.0)));
            let body = d.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
            let weld = d.dom.insert(
                body,
                InstanceBuilder::new("Weld")
                    .with_property("Part0", root)
                    .with_property("Part1", body)
                    .with_property("C0", at(0.0, 2.0, 0.0))
                    .with_property("C1", at(0.0, 0.0, 0.0)),
            );
            (root, body, weld)
        };
        let (a_root, a_body, _) = piece(&mut d, 0.0);
        let (_, b_body, b_weld) = piece(&mut d, 100.0);
        d.mark_all();
        let mut cj = ClientJoints::default();
        let none = rustudio_core::RefMap::default();
        cj.solve(&mut d, &none);
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, a_body) - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-4);
        assert!((pos(&d, b_body) - Vec3::new(100.0, 2.0, 0.0)).length() < 1e-4);
        // B's body put somewhere else unseen: only a mark on B places it again.
        d.dom.get_by_ref_mut(b_body).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(-1.0, -1.0, -1.0)));
        d.dom.get_by_ref_mut(a_root).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(10.0, 0.0, 0.0)));
        d.mark_prop(a_root, ustr("CFrame"));
        cj.solve(&mut d, &none);
        assert!((pos(&d, a_body) - Vec3::new(10.0, 2.0, 0.0)).length() < 1e-4);
        assert!((pos(&d, b_body) - Vec3::new(-1.0, -1.0, -1.0)).length() < 1e-4, "B was placed again");
        d.dom.get_by_ref_mut(b_weld).unwrap().properties.insert(ustr("C0"), Variant::CFrame(at(0.0, 3.0, 0.0)));
        d.mark_prop(b_weld, ustr("C0"));
        cj.solve(&mut d, &none);
        assert!((pos(&d, b_body) - Vec3::new(100.0, 3.0, 0.0)).length() < 1e-4);
        // A part welded on to B's body joins B's piece: B's next change
        // carries it too.
        let c = d.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let c_weld = d.dom.insert(
            c,
            InstanceBuilder::new("Weld")
                .with_property("Part0", b_body)
                .with_property("Part1", c)
                .with_property("C0", at(1.0, 0.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0)),
        );
        d.mark_tree(c);
        d.mark_tree(c_weld);
        cj.solve(&mut d, &none);
        assert!((pos(&d, c) - Vec3::new(101.0, 3.0, 0.0)).length() < 1e-4, "{:?}", pos(&d, c));
        d.dom.get_by_ref_mut(b_weld).unwrap().properties.insert(ustr("C0"), Variant::CFrame(at(0.0, 4.0, 0.0)));
        d.mark_prop(b_weld, ustr("C0"));
        cj.solve(&mut d, &none);
        assert!((pos(&d, c) - Vec3::new(101.0, 4.0, 0.0)).length() < 1e-4, "{:?}", pos(&d, c));
        assert!((pos(&d, a_body) - Vec3::new(10.0, 2.0, 0.0)).length() < 1e-4);
    }

    /// An anchored root moved by script carries a client-made limb with it.
    #[test]
    fn limbs_follow_an_anchored_root() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.find_child(root, "Workspace").unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let hrp = d.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_property("Anchored", true)
                .with_property("CFrame", at(10.0, 3.0, 9000.0)),
        );
        let torso = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)),
        );
        let arm = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)),
        );
        d.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", hrp)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, 1.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0)),
        );
        // Joined the other way round: the limb is Part0.
        d.dom.insert(
            arm,
            InstanceBuilder::new("Weld")
                .with_property("Part0", arm)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, 0.5, 0.0))
                .with_property("C1", at(1.5, 0.0, 0.0)),
        );
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &Default::default());
        let pos = |p| cframe(&d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(torso) - Vec3::new(10.0, 4.0, 9000.0)).length() < 1e-4);
        assert!((pos(arm) - Vec3::new(11.5, 3.5, 9000.0)).length() < 1e-4);
        assert!((pos(hrp) - Vec3::new(10.0, 3.0, 9000.0)).length() < 1e-4);
    }

    /// A rig's kept joints (`RigStatic`) stay what a full read finds: a
    /// Transform poses it again from them, a C1 or an attachment written
    /// reads them again.
    #[test]
    fn kept_rig_joints_follow_joint_and_attachment_writes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let limb = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let hand = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            limb,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", limb)
                .with_property("Part1", root)
                .with_property("Transform", at(-1.0, 0.0, 0.0)),
        );
        let a0 = d.dom.insert(root, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 1.0, 0.0)));
        let a1 = d.dom.insert(hand, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let held = d.dom.insert(
            hand,
            InstanceBuilder::new("AnimationConstraint").with_property("Attachment0", a0).with_property("Attachment1", a1),
        );
        let replicated = [root, limb, joint, held].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut cj = ClientJoints::default();
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        let set = |d: &mut Document, r: Ref, k: &str, v: CFrame| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(k), Variant::CFrame(v));
            d.mark_prop(r, ustr(k));
        };
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, limb), Vec3::new(1.0, 5.0, 0.0));
        assert_eq!(pos(&d, hand), Vec3::new(0.0, 6.0, 0.0));
        set(&mut d, joint, "Transform", at(-2.0, 0.0, 0.0));
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, limb), Vec3::new(2.0, 5.0, 0.0));
        // Part0 = Part1 · C1 · (C0 · Transform)⁻¹ from the root.
        set(&mut d, joint, "C1", at(0.0, 0.0, 1.0));
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, limb), Vec3::new(2.0, 5.0, 1.0));
        set(&mut d, a0, "CFrame", at(0.0, 2.0, 0.0));
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, hand), Vec3::new(0.0, 7.0, 0.0));
        let joints = cj.rig_joints[&model].clone();
        let fresh = cj.rig_structure(&d, root, &joints);
        assert!(same_structure(cj.rig_static.get(&model).expect("kept"), &fresh));
    }

    /// The client's own joints keep their listing (`RestStatic`) while only
    /// poses and parts move, and list again for a joint's C0; an
    /// attachment's frame is read when something places them again, as
    /// when every joint was read again each time.
    #[test]
    fn kept_rest_joints_follow_c0_and_attachment_writes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(0.0, 10.0, 0.0)),
        );
        let body = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let sight = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            body,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", root)
                .with_property("Part1", body)
                .with_property("C0", at(0.0, 0.0, -1.0)),
        );
        let a0 = d.dom.insert(body, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 2.0, 0.0)));
        let a1 = d.dom.insert(sight, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 0.0, 0.0)));
        d.dom.insert(
            sight,
            InstanceBuilder::new("RigidConstraint").with_property("Attachment0", a0).with_property("Attachment1", a1),
        );
        d.mark_all();
        let mut cj = ClientJoints::default();
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        let set = |d: &mut Document, r: Ref, k: &str, v: CFrame| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(k), Variant::CFrame(v));
            d.mark_prop(r, ustr(k));
        };
        let none = Default::default();
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(0.0, 10.0, -1.0));
        assert_eq!(pos(&d, sight), Vec3::new(0.0, 12.0, -1.0));
        set(&mut d, joint, "Transform", at(1.0, 0.0, 0.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(1.0, 10.0, -1.0));
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 12.0, -1.0));
        set(&mut d, joint, "C0", at(0.0, 0.0, -3.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(1.0, 10.0, -3.0));
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 12.0, -3.0));
        // (an attachment isn't one of the reads that place them again)
        set(&mut d, a0, "CFrame", at(0.0, 4.0, 0.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 12.0, -3.0));
        set(&mut d, root, "CFrame", at(0.0, 20.0, 0.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(1.0, 20.0, -3.0));
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 24.0, -3.0));
    }
}
