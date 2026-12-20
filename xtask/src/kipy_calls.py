import importlib
import os
import pkgutil
import re
import sys

import kipy.proto
from kipy import KiCad
from kipy.board_types import BoardLayer, Track, Via
from kipy.common_types import Text
from kipy.geometry import Vector2
from kipy.project_types import TextVariables
from kipy.proto.board.board_commands_pb2 import BoardFlipDirection, BoardOriginType
from kipy.proto.common.types import DocumentType, KiCadObjectType as T, MapMergeMode
from kipy.util.units import from_mm
from kipy import board_types, wrapper
from kipy.errors import ApiError
from kipy.proto.board import board_types_pb2
from kipy.proto.common.types import base_types_pb2
from kipy.util import proto as kipy_proto
from google.protobuf import descriptor_pb2, descriptor_pool, message_factory
from google.protobuf.empty_pb2 import Empty

for info in pkgutil.walk_packages(kipy.proto.__path__, "kipy.proto."):
    if info.name.endswith("_pb2"):
        try:
            importlib.import_module(info.name)
        except TypeError as error:
            print(f"skipped {info.name}: {error}", file=sys.stderr)


BOARD = sys.argv[1]
SAVE_AS = sys.argv[2]
LABEL = os.path.basename(BOARD)

NEEDS_EDITOR = "needs the editor of Kelvin: `kelvin api serve` has no tool manager"

KNOWN = {}


def reference_point_class():
    field = descriptor_pb2.FieldDescriptorProto
    file = descriptor_pb2.FileDescriptorProto(name="board/reference_point.proto", package="kiapi.board.types", syntax="proto3")
    file.dependency.extend([base_types_pb2.DESCRIPTOR.name, board_types_pb2.DESCRIPTOR.name])
    message = file.message_type.add(name="ReferencePoint")
    for number, (name, kind, type_name) in enumerate(
        [
            ("id", field.TYPE_MESSAGE, ".kiapi.common.types.KIID"),
            ("layer", field.TYPE_ENUM, ".kiapi.board.types.BoardLayer"),
            ("position", field.TYPE_MESSAGE, ".kiapi.common.types.Vector2"),
            ("size", field.TYPE_MESSAGE, ".kiapi.common.types.Distance"),
            ("locked", field.TYPE_ENUM, ".kiapi.common.types.LockedState"),
            ("parent", field.TYPE_MESSAGE, ".kiapi.common.types.KIID"),
        ],
        start=1,
    ):
        message.field.add(name=name, number=number, type=kind, type_name=type_name, label=field.LABEL_OPTIONAL)
    descriptor_pool.Default().Add(file)
    return message_factory.GetMessageClass(descriptor_pool.Default().FindMessageTypeByName("kiapi.board.types.ReferencePoint"))


class ReferencePoint(wrapper.Wrapper):
    def __init__(self, proto=None, proto_ref=None):
        self._proto = proto_ref if proto_ref is not None else REFERENCE_POINT()
        if proto is not None:
            self._proto.CopyFrom(proto)

    @property
    def id(self):
        return self._proto.id

    @property
    def position(self):
        return self._proto.position


REFERENCE_POINT = reference_point_class()
kipy_proto._any_urls["type.googleapis.com/kiapi.board.types.ReferencePoint"] = REFERENCE_POINT
board_types._proto_to_object[REFERENCE_POINT] = ReferencePoint

PCB_OBJECT_TYPES = [
    T.KOT_PCB_FOOTPRINT,
    T.KOT_PCB_PAD,
    T.KOT_PCB_SHAPE,
    T.KOT_PCB_REFERENCE_IMAGE,
    T.KOT_PCB_TEXT,
    T.KOT_PCB_TEXTBOX,
    T.KOT_PCB_TABLE,
    T.KOT_PCB_TRACE,
    T.KOT_PCB_VIA,
    T.KOT_PCB_ARC,
    T.KOT_PCB_DIMENSION,
    T.KOT_PCB_ZONE,
    T.KOT_PCB_GROUP,
    T.KOT_PCB_BARCODE,
]

counts = {"calls": 0, "passed": 0, "known": 0, "failed": 0}


class Unavailable(Exception):
    pass


def kiapi(full_name):
    try:
        descriptor = descriptor_pool.Default().FindMessageTypeByName(f"kiapi.{full_name}")
    except KeyError:
        raise Unavailable(f"kicad-python ships no message kiapi.{full_name}") from None
    return message_factory.GetMessageClass(descriptor)


def run(name, function):
    counts["calls"] += 1
    expected = KNOWN.get(name)
    try:
        function()
    except Unavailable as error:
        counts["calls"] -= 1
        print(f"UNAVAILABLE {name}: {error}")
        return
    except Exception as error:
        text = f"{type(error).__name__}: {error}".replace("\n", " ")[:240]
        if expected is not None and expected in text:
            counts["known"] += 1
            print(f"KNOWN {name}: {expected}")
        else:
            counts["failed"] += 1
            print(f"FAIL {name}: {text}")
        return
    if expected is not None:
        counts["failed"] += 1
        print(f"FAIL {name}: listed as not answered but it passed; remove it from KNOWN")
    else:
        counts["passed"] += 1
        print(f"PASS {name}")


def require(condition, message):
    if not condition:
        raise AssertionError(message)


text = open(BOARD, encoding="utf-8").read()
file_items = re.findall(r"^(?:\t|  )\((segment|arc|via|footprint|module|zone)[\s)]", text, re.M)
in_file = {kind: file_items.count(kind) for kind in set(file_items)}
in_file_footprints = in_file.get("footprint", 0) + in_file.get("module", 0)
in_file_tracks = in_file.get("segment", 0) + in_file.get("arc", 0)

kicad = KiCad(timeout_ms=120000)
board = kicad.get_board()
sent = set()
client_class = type(board._kicad)
send_of_kipy = client_class.send


def recording_send(client, command, *arguments):
    sent.add(command.DESCRIPTOR.full_name)
    return send_of_kipy(client, command, *arguments)


client_class.send = recording_send
project = board.get_project()
state = {}


def plain_text():
    value = Text()
    value.value = "R1"
    return value


def new_track(x):
    track = Track()
    track.start = Vector2.from_xy(from_mm(x), from_mm(300))
    track.end = Vector2.from_xy(from_mm(x + 10), from_mm(300))
    track.layer = BoardLayer.BL_F_Cu
    track.width = from_mm(0.25)
    return track


def check_get_version():
    require(str(kicad.get_version()).startswith("10."), "version")


def check_open_documents():
    documents = kicad.get_open_documents(DocumentType.DOCTYPE_PCB)
    require(len(documents) == 1, f"{len(documents)} boards open")
    require(documents[0].board_filename == LABEL, documents[0].board_filename)


def check_binary_path():
    require(os.path.basename(kicad.get_kicad_binary_path("pcbnew")).lower().startswith("pcbnew"), "binary path")


def check_plugin_settings_path():
    require(kicad.get_plugin_settings_path("org.kicad.gate").endswith("org.kicad.gate"), "plugin path")


def check_text_extents():
    box = kicad.get_text_extents(plain_text())
    require(box.size.x > 0 and box.size.y > 0, "empty extents")


def check_text_shapes():
    require(len(kicad.get_text_as_shapes([plain_text()])) == 1, "shape count")


def check_get_project():
    document = kicad.get_open_documents(DocumentType.DOCTYPE_PCB)[0]
    require(kicad.get_project(document).name == project.name, "project name")


def check_project_name():
    require(project.name == LABEL.rsplit(".", 1)[0], project.name)


def check_net_classes():
    classes = project.get_net_classes()
    require(any(net_class.name == "Default" for net_class in classes), "no Default class")


def check_text_variables():
    gate = TextVariables()
    gate["GATE"] = "kipy"
    project.set_text_variables(gate)
    require(project.get_text_variables().variables.get("GATE") == "kipy", "variable not set")
    require(project.expand_text_variables(["${GATE}"]) == ["kipy"], "variable not expanded")
    del gate["GATE"]
    project.set_text_variables(gate, MapMergeMode.MMM_REPLACE)
    require("GATE" not in project.get_text_variables().variables, "variable not removed")


def check_nets():
    nets = board.get_nets()
    require(len(nets) > 1, "no nets")
    state["nets"] = nets


def check_pads():
    state["pads"] = board.get_pads()
    require(len(state["pads"]) > 0, "no pads")


def check_tracks():
    state["tracks"] = board.get_tracks()
    require(len(state["tracks"]) == in_file_tracks, f"{len(state['tracks'])} tracks, file has {in_file_tracks}")


def check_vias():
    state["vias"] = board.get_vias()
    require(len(state["vias"]) == in_file.get("via", 0), f"{len(state['vias'])} vias, file has {in_file.get('via', 0)}")


def check_zones():
    require(len(board.get_zones()) == in_file.get("zone", 0), "zone count")


def check_footprints():
    footprints = board.get_footprints()
    require(len(footprints) == in_file_footprints, f"{len(footprints)} footprints, file has {in_file_footprints}")
    require(all(footprint.reference_field.text.value for footprint in footprints), "empty reference")


def check_items_footprint():
    require(len(board.get_items(types=[T.KOT_PCB_FOOTPRINT])) == in_file_footprints, "footprint count")


def make_type_check(kind):
    def check():
        board.get_items(types=[kind])

    return check


def check_items_by_net():
    net = next(net for net in state["nets"] if net.name)
    items = board.get_items_by_net(net)
    require(len(items) > 0, "no items on the net")


def check_items_by_netclass():
    require(len(board.get_items_by_netclass("Default")) > 0, "no items in Default")


def check_netclass_for_nets():
    nets = [net for net in state["nets"] if net.name][:2]
    result = board.get_netclass_for_nets(nets)
    require(set(result) == {net.name for net in nets}, "net names")


def check_items_by_id():
    track = state["tracks"][0]
    items = board.get_items_by_id([track.id])
    require(len(items) == 1 and items[0].id.value == track.id.value, "item by id")


def check_bounding_box():
    box = board.get_item_bounding_box(state["tracks"][0])
    require(box.size.x > 0 and box.size.y > 0, "empty box")


def check_hit_test():
    track = state["tracks"][0]
    require(board.hit_test(track, track.start, 0), "no hit on the start of the track")


def check_connected_items():
    require(len(board.get_connected_items(state["tracks"][0])) >= 1, "no connected items")


def check_pad_shapes():
    require(len(board.get_pad_shapes_as_polygons(state["pads"][:2], BoardLayer.BL_F_Cu)) == 2, "pad shapes")


def check_padstack_presence():
    require(len(board.check_padstack_presence_on_layers(state["pads"][:2], [BoardLayer.BL_F_Cu])) == 2, "padstack")


def check_layer_name():
    require(board.get_layer_name(BoardLayer.BL_F_Cu) != "", "layer name")


def check_layer_by_name():
    require(board.get_layer_by_name("F.Cu") == BoardLayer.BL_F_Cu, "layer by name")


def check_expand_text():
    require(len(board.expand_text_variables(["${TITLE}"])) == 1, "expand")


def check_origin():
    grid = board.get_origin(BoardOriginType.BOT_GRID)
    board.set_origin(BoardOriginType.BOT_GRID, Vector2.from_xy(from_mm(1), from_mm(2)))
    moved = board.get_origin(BoardOriginType.BOT_GRID)
    board.set_origin(BoardOriginType.BOT_GRID, grid)
    require(moved.x == from_mm(1) and moved.y == from_mm(2), "grid origin not set")
    board.get_origin(BoardOriginType.BOT_DRILL)


def check_title_block():
    original = board.get_title_block_info()
    changed = board.get_title_block_info()
    changed.title = "kipy gate"
    board.set_title_block_info(changed)
    require(board.get_title_block_info().title == "kipy gate", "title not set")
    board.set_title_block_info(original)


def check_layers():
    enabled = board.get_enabled_layers()
    require(BoardLayer.BL_F_Cu in enabled, "F.Cu not enabled")
    visible = board.get_visible_layers()
    board.set_visible_layers([BoardLayer.BL_F_Cu])
    require(list(board.get_visible_layers()) == [BoardLayer.BL_F_Cu], "visible layers not set")
    board.set_visible_layers(visible)
    board.set_active_layer(BoardLayer.BL_B_Cu)
    require(board.get_active_layer() == BoardLayer.BL_B_Cu, "active layer not set")
    board.set_active_layer(BoardLayer.BL_F_Cu)
    count = board.get_copper_layer_count()
    require(count in (2, 4, 6, 8), f"copper layer count {count}")


def check_enabled_layers():
    count = board.get_copper_layer_count()
    original = list(board.get_enabled_layers())
    board.set_enabled_layers(count, original)
    require(sorted(board.get_enabled_layers()) == sorted(original), "enabled layers changed")


def check_appearance():
    settings = board.get_editor_appearance_settings()
    board.set_editor_appearance_settings(settings)


def check_selection():
    tracks = state["tracks"]
    board.clear_selection()
    board.add_to_selection(tracks[:2])
    require(len(board.get_selection()) == 2, "selection size after add")
    board.remove_from_selection(tracks[:1])
    require(len(board.get_selection()) == 1, "selection size after remove")
    board.clear_selection()
    require(len(board.get_selection()) == 0, "selection not cleared")


def check_commit_update():
    track = board.get_items_by_id([state["tracks"][0].id])[0]
    width = track.width
    commit = board.begin_commit()
    track.width = width + from_mm(0.01)
    board.update_items([track])
    board.push_commit(commit, "widen")
    require(board.get_items_by_id([track.id])[0].width == width + from_mm(0.01), "width not updated")
    state["widened"] = (track.id, width)


def check_revert():
    track_id, width = state["widened"]
    board.revert()
    require(board.get_items_by_id([track_id])[0].width == width, "revert did not restore the width")


def check_commit_drop():
    before = len(board.get_tracks())
    commit = board.begin_commit()
    board.remove_items([board.get_tracks()[1]])
    board.drop_commit(commit)
    require(len(board.get_tracks()) == before, "dropped commit changed the board")


def check_commit_create_remove():
    before = len(board.get_tracks())
    commit = board.begin_commit()
    created = board.create_items([new_track(100), new_track(120)])
    board.push_commit(commit, "add")
    require(len(created) == 2 and len(board.get_tracks()) == before + 2, "tracks not created")
    commit = board.begin_commit()
    board.remove_items(created[:1])
    board.push_commit(commit, "remove")
    require(len(board.get_tracks()) == before + 1, "track not removed")
    board.remove_items_by_id(created[1].id)
    require(len(board.get_tracks()) == before, "track not removed by id")


def check_create_via():
    before = len(board.get_vias())
    via = Via()
    via.position = Vector2.from_xy(from_mm(310), from_mm(310))
    created = board.create_items([via])
    require(len(board.get_vias()) == before + 1, "via not created")
    board.remove_items(created)


def check_flip():
    created = board.create_items([new_track(200)])
    flipped = board.flip_items(created)
    require(len(flipped) == 1 and flipped[0].layer == BoardLayer.BL_B_Cu, "track not flipped to the bottom")
    again = board.flip_items_by_id(flipped[0].id, BoardFlipDirection.BFD_LEFT_RIGHT)
    require(len(again) == 1 and again[0].layer == BoardLayer.BL_F_Cu, "track not flipped back")
    board.remove_items(again)


def check_refill():
    board.refill_zones(block=True)


def check_get_as_string():
    require(board.get_as_string().startswith("(kicad_pcb"), "not a board file")


def check_save():
    board.save()


def check_save_as():
    board.save_as(SAVE_AS, overwrite=True, include_project=False)
    require(os.path.exists(SAVE_AS), "copy not written")


def refused_without_editor(call):
    try:
        call()
    except ApiError as error:
        require(NEEDS_EDITOR in str(error), f"another answer: {error}")
        return
    raise AssertionError("the headless server runs an editor action")


def check_run_action_without_editor():
    refused_without_editor(lambda: kicad.run_action("pcbnew.Control.zoomFitScreen"))


def check_selection_string():
    board.clear_selection()
    require(board.get_selection_as_string() == "", "an empty selection gives text")
    board.add_to_selection(state["tracks"][:2])
    contents = board.get_selection_as_string()
    board.clear_selection()
    require(contents.startswith("(kicad_pcb"), "the text is not a board")
    require(contents.count("(segment") + contents.count("(arc") == 2, "the text does not hold the two selected tracks")


def check_selection_string_footprint():
    footprints = board.get_footprints()
    board.clear_selection()
    board.add_to_selection(footprints[0])
    contents = board.get_selection_as_string()
    board.clear_selection()
    require(contents.startswith("(footprint "), "a lone footprint is not written as a footprint")
    require("(kicad_pcb" not in contents, "a lone footprint is written inside a board")
    require("(locked" not in contents, "the copy of a lone footprint is locked")
    require("(net " not in contents, "a pad of the copy of a lone footprint has a net")


def check_interactive_move_without_editor():
    refused_without_editor(lambda: board.interactive_move([state["tracks"][0].id]))


def check_reference_points():
    footprints = board.get_footprints()
    points = [item for footprint in footprints for item in footprint.definition.items if isinstance(item, ReferencePoint)]
    in_file = len(re.findall(r"^\s+\(point$", text, re.M))
    require(len(points) == in_file, f"{len(points)} reference points, the file has {in_file}")
    require(all(point.id.value for point in points), "a reference point without an id")


def request(full_name, response=None, **fields):
    command = kiapi(full_name)()
    for field in ("board", "document"):
        if field in command.DESCRIPTOR.fields_by_name:
            getattr(command, field).CopyFrom(board._doc)
    for name, value in fields.items():
        if isinstance(value, list):
            getattr(command, name).extend(value)
        elif hasattr(value, "DESCRIPTOR"):
            getattr(command, name).CopyFrom(value)
        else:
            setattr(command, name, value)
    return board._kicad.send(command, Empty if response is None else kiapi(response))


def variant_names():
    listed = request("common.commands.GetVariants", "common.commands.VariantsResponse")
    return {variant.name: variant.description for variant in listed.variants}


def current_variant():
    return request("common.commands.GetCurrentVariant", "common.commands.CurrentVariantResponse").name


def check_get_variants():
    state["variants"] = variant_names()


def check_add_variant():
    request("common.commands.AddVariant", name="KipyA", description="first")
    require(variant_names().get("KipyA") == "first", "variant not added")


def check_set_variant_description():
    request("common.commands.SetVariantDescription", name="KipyA", description="second")
    require(variant_names().get("KipyA") == "second", "description not set")


def check_copy_variant():
    request("common.commands.CopyVariant", old_name="KipyA", new_name="KipyB")
    require("KipyB" in variant_names(), "variant not copied")


def check_rename_variant():
    request("common.commands.RenameVariant", old_name="KipyB", new_name="KipyC")
    names = variant_names()
    require("KipyC" in names and "KipyB" not in names, "variant not renamed")


def check_set_current_variant():
    request("common.commands.SetCurrentVariant", name="KipyA")
    require(current_variant() == "KipyA", "current variant not set")


def check_delete_variant():
    for name in ("KipyA", "KipyC"):
        request("common.commands.DeleteVariant", name=name)
    require(variant_names() == state["variants"], "variants not deleted")


def embedded_files():
    return request("board.commands.GetEmbeddedFiles", "common.types.EmbeddedFiles")


def held_embedded_files():
    if "embedded" not in state:
        raise Unavailable("GetEmbeddedFiles is unavailable, so no files are held")
    return state["embedded"]


def check_get_embedded_files():
    state["embedded"] = embedded_files()


def check_add_embedded_files():
    request("board.commands.AddEmbeddedFiles", files=held_embedded_files())
    require(embedded_files() == state["embedded"], "adding the held files changed them")


def check_set_embedded_files():
    request("board.commands.SetEmbeddedFiles", files=held_embedded_files())
    require(embedded_files() == state["embedded"], "setting the held files changed them")


def check_inject_drc_error():
    position = kiapi("common.types.Vector2")(x_nm=1000, y_nm=2000)
    answer = request("board.commands.InjectDrcError", "board.commands.InjectDrcErrorResponse", severity=1, message="kipy gate", position=position)
    require(answer.marker.value, "no marker id")


def check_parse_and_create():
    request("common.commands.ParseAndCreateItemsFromString", "common.commands.CreateItemsResponse", contents='(footprint "x")')


def check_set_net_classes():
    def classes():
        return request("common.commands.GetNetClasses", "common.commands.NetClassesResponse").net_classes

    before = list(classes())
    request("common.commands.SetNetClasses", net_classes=before, merge_mode=MapMergeMode.MMM_MERGE)
    after = list(classes())
    require([(held.name, held.board.clearance.value_nm) for held in after] == [(held.name, held.board.clearance.value_nm) for held in before], "setting the held net classes changed them")


def simple(name, call):
    run(name, lambda: call())


run("kicad.ping", kicad.ping)
run("kicad.get_version", check_get_version)
simple("kicad.get_api_version", kicad.get_api_version)
run("kicad.get_open_documents", check_open_documents)
run("kicad.get_kicad_binary_path", check_binary_path)
run("kicad.get_plugin_settings_path", check_plugin_settings_path)
run("kicad.get_project", check_get_project)
run("kicad.get_text_extents", check_text_extents)
run("kicad.get_text_as_shapes", check_text_shapes)
run("kicad.run_action", check_run_action_without_editor)
run("project.name", check_project_name)
run("project.get_net_classes", check_net_classes)
run("project.text_variables", check_text_variables)
run("board.get_nets", check_nets)
run("board.get_pads", check_pads)
run("board.get_tracks", check_tracks)
run("board.get_vias", check_vias)
run("board.get_zones", check_zones)
run("board.get_footprints", check_footprints)
run("board.get_items(FOOTPRINT)", check_items_footprint)
for kind in PCB_OBJECT_TYPES:
    label = T.Name(kind).replace("KOT_PCB_", "")
    if label != "FOOTPRINT":
        run(f"board.get_items({label})", make_type_check(kind))
simple("board.get_shapes", board.get_shapes)
simple("board.get_text", board.get_text)
simple("board.get_dimensions", board.get_dimensions)
simple("board.get_groups", board.get_groups)
simple("board.get_barcodes", board.get_barcodes)
simple("board.get_reference_images", board.get_reference_images)
simple("board.get_stackup", board.get_stackup)
simple("board.get_graphics_defaults", board.get_graphics_defaults)
run("board.get_items_by_net", check_items_by_net)
run("board.get_items_by_netclass", check_items_by_netclass)
run("board.get_netclass_for_nets", check_netclass_for_nets)
run("board.get_items_by_id", check_items_by_id)
run("board.get_item_bounding_box", check_bounding_box)
run("board.hit_test", check_hit_test)
run("board.get_connected_items", check_connected_items)
run("board.get_pad_shapes_as_polygons", check_pad_shapes)
run("board.check_padstack_presence_on_layers", check_padstack_presence)
run("board.get_layer_name", check_layer_name)
run("board.get_layer_by_name", check_layer_by_name)
run("board.expand_text_variables", check_expand_text)
run("board.origin", check_origin)
run("board.title_block", check_title_block)
run("board.layers", check_layers)
run("board.set_enabled_layers", check_enabled_layers)
run("board.editor_appearance_settings", check_appearance)
run("board.selection", check_selection)
run("board.get_selection_as_string", check_selection_string)
run("board.get_selection_as_string(footprint)", check_selection_string_footprint)
run("board.interactive_move", check_interactive_move_without_editor)
run("board.get_footprints(reference points)", check_reference_points)
run("board.commit.update_items", check_commit_update)
run("board.revert", check_revert)
run("board.commit.drop", check_commit_drop)
run("board.commit.create_items+remove_items", check_commit_create_remove)
run("board.create_items(via)", check_create_via)
run("board.flip_items", check_flip)
run("board.refill_zones", check_refill)
run("board.get_as_string", check_get_as_string)
run("GetVariants", check_get_variants)
run("AddVariant", check_add_variant)
run("SetVariantDescription", check_set_variant_description)
run("CopyVariant", check_copy_variant)
run("RenameVariant", check_rename_variant)
run("SetCurrentVariant", check_set_current_variant)
run("DeleteVariant", check_delete_variant)
run("GetEmbeddedFiles", check_get_embedded_files)
run("AddEmbeddedFiles", check_add_embedded_files)
run("SetEmbeddedFiles", check_set_embedded_files)
run("InjectDrcError", check_inject_drc_error)
run("ParseAndCreateItemsFromString", check_parse_and_create)
run("SetNetClasses", check_set_net_classes)
run("board.save", check_save)
run("board.save_as", check_save_as)

print("SENT " + " ".join(sorted(sent)))
print(f"SUMMARY {LABEL} calls {counts['calls']} passed {counts['passed']} known {counts['known']} failed {counts['failed']}")
sys.exit(0 if counts["failed"] == 0 else 1)
