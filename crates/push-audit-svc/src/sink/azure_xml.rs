//! The XML answer of Azure that push-audit reads: a page of the blob versions in a container.
//! A page must name each blob and its version, and say when each version was written.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::SinkError;
use super::bucket::{ObjectVersion, Page, Tier};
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
    #[serde(rename = "Content-Length")]
    content_length: Option<u64>,
    #[serde(rename = "AccessTier")]
    access_tier: Option<String>,
    #[serde(rename = "ArchiveStatus")]
    archive_status: Option<String>,
    #[serde(rename = "LegalHold")]
    legal_hold: Option<String>,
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

/// The names and versions on a page that are under a legal hold. The list must have been asked for
/// them with `include=legalhold`.
pub fn held_versions(xml: &str) -> Result<Vec<(String, String)>, SinkError> {
    let answer: EnumerationResults = parse(xml, "EnumerationResults")?;
    let blobs = answer.blobs.map(|blobs| blobs.blob).unwrap_or_default();
    let held = blobs.into_iter().filter(|blob| {
        let hold = blob.properties.legal_hold.as_deref();
        hold.is_some_and(|hold| hold.eq_ignore_ascii_case("true"))
    });
    Ok(held
        .filter_map(|blob| Some((blob.name, blob.version_id?)))
        .collect())
}

fn version(blob: Blob) -> Result<(ObjectVersion, bool), SinkError> {
    let version = blob.version_id.filter(|id| !id.is_empty());
    let written = DateTime::parse_from_rfc2822(&blob.properties.last_modified);
    let (Some(version), Ok(written)) = (version, written) else {
        return Err(unreadable());
    };
    let properties = blob.properties;
    let found = ObjectVersion {
        name: blob.name,
        version,
        delete_marker: false,
        written: Some(written.with_timezone(&Utc)),
        tier: Tier::from_properties(
            properties.access_tier.as_deref(),
            properties.archive_status.as_deref(),
        ),
        size: properties.content_length,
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
        <Content-Length>2048</Content-Length><AccessTier>Archive</AccessTier>\
        </Properties></Blob>\
        <Blob><Name>archive/days/c</Name><VersionId>2026-12-21T07:00:00.0000000Z</VersionId>\
        <Properties><Last-Modified>Mon, 21 Dec 2026 07:00:00 GMT</Last-Modified>\
        <AccessTier>Archive</AccessTier><ArchiveStatus>rehydrate-pending-to-cold</ArchiveStatus>\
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
                ("archive/days/c", "2026-12-21T07:00:00.0000000Z", false),
            ]
        );
        let written = "2026-12-21T05:00:00Z".parse().unwrap();
        assert_eq!(page.versions[0].0.written, Some(written));
        assert_eq!(page.next.as_deref(), Some("page-2"));
    }

    #[test]
    fn a_page_shows_the_tier_and_the_size_of_each_version() {
        let page = blobs_page(PAGE).unwrap();

        let tiers: Vec<_> = page
            .versions
            .iter()
            .map(|(one, _)| (one.tier, one.size))
            .collect();
        assert_eq!(
            tiers,
            [
                (None, None),
                (Some(Tier::Archive), Some(2048)),
                (Some(Tier::Rehydrating), None),
            ]
        );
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
