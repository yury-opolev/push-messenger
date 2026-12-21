//! The XML answer of Azure that push-audit reads: a page of the blob versions in a container.
//! A page must name each blob and its version, and say when each version was written.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::SinkError;
use super::bucket::{ObjectVersion, Page};
use super::s3_xml::{parse, unreadable};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EnumerationResults {
    blobs: Option<Blobs>,
    next_marker: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Blobs {
    #[serde(default)]
    blob: Vec<Blob>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Blob {
    name: String,
    version_id: Option<String>,
    #[serde(default)]
    is_current_version: bool,
    properties: Properties,
}

#[derive(Deserialize)]
struct Properties {
    #[serde(rename = "Last-Modified")]
    last_modified: String,
}

/// One page of a list of blobs with their versions.
pub fn blobs_page(xml: &str) -> Result<Page, SinkError> {
    let answer: EnumerationResults = parse(xml, "EnumerationResults")?;
    let blobs = answer.blobs.map(|blobs| blobs.blob).unwrap_or_default();
    let versions = blobs
        .into_iter()
        .map(version)
        .collect::<Result<Vec<_>, _>>()?;
    let next = answer.next_marker.filter(|marker| !marker.is_empty());
    Ok(Page { versions, next })
}

fn version(blob: Blob) -> Result<(ObjectVersion, bool), SinkError> {
    let version = blob.version_id.filter(|id| !id.is_empty());
    let written = DateTime::parse_from_rfc2822(&blob.properties.last_modified);
    let (Some(version), Ok(written)) = (version, written) else {
        return Err(unreadable());
    };
    let found = ObjectVersion {
        name: blob.name,
        version,
        delete_marker: false,
        written: Some(written.with_timezone(&Utc)),
    };
    Ok((found, blob.is_current_version))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
        <EnumerationResults ServiceEndpoint=\"https://account.blob.core.windows.net/\" \
        ContainerName=\"trail\"><Prefix>archive/days/</Prefix><Blobs>\
        <Blob><Name>archive/days/a</Name><VersionId>2026-12-21T05:00:00.0000000Z</VersionId>\
        <IsCurrentVersion>true</IsCurrentVersion><Properties>\
        <Last-Modified>Mon, 21 Dec 2026 05:00:00 GMT</Last-Modified></Properties></Blob>\
        <Blob><Name>archive/days/b</Name><VersionId>2026-12-21T06:00:00.0000000Z</VersionId>\
        <Properties><Last-Modified>Mon, 21 Dec 2026 06:00:00 GMT</Last-Modified>\
        </Properties></Blob></Blobs><NextMarker>page-2</NextMarker></EnumerationResults>";

    #[test]
    fn a_page_names_each_version_its_write_time_and_the_next_page() {
        let page = blobs_page(PAGE).unwrap();

        let found: Vec<(&str, &str, bool)> = page
            .versions
            .iter()
            .map(|(one, current)| (one.name.as_str(), one.version.as_str(), *current))
            .collect();
        assert_eq!(
            found,
            [
                ("archive/days/a", "2026-12-21T05:00:00.0000000Z", true),
                ("archive/days/b", "2026-12-21T06:00:00.0000000Z", false),
            ]
        );
        let written = "2026-12-21T05:00:00Z".parse().unwrap();
        assert_eq!(page.versions[0].0.written, Some(written));
        assert_eq!(page.next.as_deref(), Some("page-2"));
    }

    #[test]
    fn an_empty_page_ends_the_list_and_a_broken_one_is_refused() {
        let empty = "<EnumerationResults><Blobs /><NextMarker /></EnumerationResults>";
        let page = blobs_page(empty).unwrap();
        assert!(page.versions.is_empty());
        assert_eq!(page.next, None);

        let unversioned = PAGE.replace("<VersionId>2026-12-21T05:00:00.0000000Z</VersionId>", "");
        let undated = PAGE.replace("Mon, 21 Dec 2026 05:00:00 GMT", "yesterday");
        for broken in [
            unversioned.as_str(),
            undated.as_str(),
            "<Error />",
            "not xml",
        ] {
            let refused = blobs_page(broken).unwrap_err();
            assert!(refused.to_string().contains("cannot be read"), "{refused}");
        }
    }
}
