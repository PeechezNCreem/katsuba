use std::{
    fs,
    io::{self, BufReader, BufWriter, IsTerminal, Write},
    path::PathBuf,
    sync::Arc,
};

use eyre::Context;
use quick_xml::{
    events::{BytesEnd, BytesStart, BytesText, Event},
    Writer,
};
use katsuba_object_property::{Value, value};
use katsuba_types::{Property, TypeList};
use crate::cli::OutputSource;

/// Reads all the given type list paths and merges them into a single
/// [`TypeList`] instance.
pub fn merge_type_lists(paths: Vec<PathBuf>) -> eyre::Result<TypeList> {
    let (first, rest) = paths
        .split_first()
        .ok_or_else(|| eyre::eyre!("at least one type list is required for deserialization"))?;

    let first = fs::File::open(first)
        .with_context(|| format!("failed to open type list at '{}'", first.display()))?;
    let mut list = TypeList::from_reader(BufReader::new(first))?;

    // Merge remaining type lists into `list`.
    for path in rest {
        let file = fs::File::open(path)
            .with_context(|| format!("failed to open type list at '{}'", path.display()))?;
        let next = TypeList::from_reader(BufReader::new(file))?;

        list.merge(next);
    }

    Ok(list)
}

/// Recursively converts all [`Value::Enum`] components in the provided
/// [`Value`] into strings.
///
/// This makes the CLI output easier to interpret for humans.
pub fn stringify_enums(value: &mut Value, types: &TypeList) {
    fn visit_object(obj: &mut value::Object, types: &TypeList) {
        let type_def = types.0.get(&obj.type_hash).unwrap();
        for property in type_def.properties.values() {
            if let Some(value) = obj.get_mut(&property.name) {
                visit_property(value, types, property);
            }
        }
    }

    fn visit_property(value: &mut Value, types: &TypeList, property: &Property) {
        match value {
            Value::Enum(v) => {
                if let Ok(v) = property.encode_enum_variant(*v) {
                    *value = Value::String(value::CxxStr(v.into_bytes()));
                } else {
                    log::warn!("Failed to stringify enum variant of {}: {v}", property.name);
                }
            }

            Value::List(list) => {
                for nested in list {
                    visit_property(nested, types, property);
                }
            }

            Value::Object(obj) => visit_object(obj, types),

            _ => (),
        }
    }

    if let Value::Object(obj) = value {
        visit_object(obj, types);
    }
}

pub(super) fn write_as_xml(
    inpath: Option<PathBuf>,
    value: Value,
    out: OutputSource,
    types: Arc<TypeList>,
) -> eyre::Result<()> {
    match (out, inpath) {
        (OutputSource::Stdout, _) => serialize_xml_to_output_source(None, &value, &types),
        (OutputSource::File(path), _) => serialize_xml_to_output_source(Some(path), &value, &types),
        (OutputSource::Dir(mut out, suffix), Some(path)) => {
            // Create a file named after the input in the output directory.
            let infile = path.with_extension(suffix);
            out.push(infile.file_name().unwrap());

            serialize_xml_to_output_source(Some(out), &value, &types)
        }

        (OutputSource::Dir(..), None) => Err(eyre::eyre!(
            "output path for stdin input is directory; specify a file path instead"
        )),
    }
}

pub fn serialize_xml_to_output_source(
    out: Option<PathBuf>,
    value: &Value,
    types: &TypeList,
) -> eyre::Result<()> {
    if let Some(out) = out {
        let file = fs::File::create(&out)?;
        let mut writer = BufWriter::new(file);
        write_xml(&mut writer, value, types, false)?;
        writer.flush()?;
    } else {
        let mut stdout = io::stdout().lock();
        if stdout.is_terminal() {
            write_xml(&mut stdout, value, types, true)?;
            writeln!(stdout)?;
        } else {
            write_xml(&mut stdout, value, types, false)?;
        }
    }

    Ok(())
}

fn write_xml<W: Write>(
    mut writer: W,
    value: &Value,
    types: &TypeList,
    pretty: bool,
) -> eyre::Result<()> {
    let mut xml_writer = if pretty {
        Writer::new_with_indent(&mut writer, b' ', 2)
    } else {
        Writer::new(&mut writer)
    };

    if let Value::Object(obj) = value {
        xml_writer.write_event(Event::Start(BytesStart::new("Objects")))?;
        write_object(&mut xml_writer, obj, types)?;
        xml_writer.write_event(Event::End(BytesEnd::new("Objects")))?;
        Ok(())
    } else {
        Err(eyre::eyre!(
            "root value must be an object"
        ))
    }
}

fn write_object<W: Write>(
    writer: &mut Writer<W>,
    obj: &value::Object,
    types: &TypeList,
) -> quick_xml::Result<()> {

    let type_name = types.0.get(&obj.type_hash)
        .map(|t| t.name.clone())
        .expect("cannot find type hash for an object which was already deserialized");

    let mut class = BytesStart::new("Class");
    class.push_attribute(("Name", type_name.as_ref()));

    writer.write_event(Event::Start(class))?;

    for (name, value) in &obj.inner {
        write_value(writer, name, value, types)?;
    }

    writer.write_event(Event::End(BytesEnd::new("Class")))?;

    Ok(())
}

fn write_value<W: Write>(
    writer: &mut Writer<W>,
    name: &str,
    value: &Value,
    types: &TypeList,
) -> quick_xml::Result<()> {
    match value {
        Value::Object(obj) => {
            writer.write_event(Event::Start(BytesStart::new(name)))?;
            write_object(writer, obj, types)?;
            writer.write_event(Event::End(BytesEnd::new(name)))?;
        }

        Value::List(list) => {
            for item in &list.inner {
                writer.write_event(Event::Start(BytesStart::new(name)))?;
                write_simple(writer, item)?;
                writer.write_event(Event::End(BytesEnd::new(name)))?;
            }
        }

        _ => {
            writer.write_event(Event::Start(BytesStart::new(name)))?;
            write_simple(writer, value)?;
            writer.write_event(Event::End(BytesEnd::new(name)))?;
        }
    }

    Ok(())
}

fn write_simple<W: Write>(
    writer: &mut Writer<W>,
    value: &Value,
) -> quick_xml::Result<()> {
    match value {
        Value::Empty => {}

        Value::Unsigned(v) => write_text(writer, &v.to_string())?,
        Value::Signed(v) => write_text(writer, &v.to_string())?,
        Value::Float(v) => write_text(writer, &v.to_string())?,
        Value::Bool(v) => write_text(writer, if *v { "true" } else { "false" })?,

        Value::String(s) => write_text(writer, &format!("{}", s))?,
        Value::WString(s) => write_text(writer, &format!("{}", s))?,

        Value::Enum(v) => write_text(writer, &v.to_string())?,

        Value::Color(c) => write_text(writer, &format!("{},{},{},{}", c.r, c.g, c.b, c.a))?,
        Value::Vec3(v) => write_text(writer, &format!("{},{},{}", v.x, v.y, v.z))?,
        Value::Quat(q) => write_text(writer, &format!("{},{},{},{}", q.x, q.y, q.z, q.w))?,
        Value::Euler(e) => write_text(writer, &format!("{},{},{}", e.pitch, e.yaw, e.roll))?,
        Value::Mat3x3(m) => {
            let m = m.as_ref();
            write_text(writer, &format!(
                "{},{},{},{},{},{},{},{},{}",
                m.i[0], m.i[1], m.i[2],
                m.j[0], m.j[1], m.j[2],
                m.k[0], m.k[1], m.k[2],
            ))?
        },

        Value::PointInt(p) => write_text(writer, &format!("{} {}", p.x, p.y))?,
        Value::PointUChar(p) => write_text(writer, &format!("{} {}", p.x, p.y))?,
        Value::PointUInt(p) => write_text(writer, &format!("{} {}", p.x, p.y))?,
        Value::PointFloat(p) => write_text(writer, &format!("{} {}", p.x, p.y))?,

        Value::SizeInt(s) => write_text(writer, &format!("{} {}", s.width, s.height))?,

        Value::RectInt(r) => write_text(writer, &format!("{} {} {} {}", r.left, r.top, r.right, r.bottom))?,
        Value::RectFloat(r) => write_text(writer, &format!("{} {} {} {}", r.left, r.top, r.right, r.bottom))?,

        _ => write_text(writer, &format!("{:?}", value))?,
    }

    Ok(())
}

fn write_text<W: Write>(writer: &mut Writer<W>, s: &str) -> quick_xml::Result<()> {
    Ok(writer.write_event(Event::Text(BytesText::new(s)))?)
}
