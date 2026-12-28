// Checks Word, Excel and PowerPoint files against the Office file format's
// rules with Microsoft's own Open XML SDK validator, for GitHub's office job.
using DocumentFormat.OpenXml;
using DocumentFormat.OpenXml.Packaging;
using DocumentFormat.OpenXml.Validation;

var failed = 0;
foreach (var path in args)
{
    OpenXmlPackage doc = Path.GetExtension(path).ToLowerInvariant() switch
    {
        ".docx" => WordprocessingDocument.Open(path, false),
        ".xlsx" => SpreadsheetDocument.Open(path, false),
        ".pptx" => PresentationDocument.Open(path, false),
        _ => throw new ArgumentException($"not an Office file: {path}"),
    };
    using (doc)
    {
        var errors = new OpenXmlValidator(FileFormatVersions.Office2019).Validate(doc).ToList();
        Console.WriteLine($"{Path.GetFileName(path)}: {errors.Count} problems");
        foreach (var e in errors.Take(20))
            Console.WriteLine($"  {e.Part?.Uri} {e.Path?.XPath}: {e.Description}");
        if (errors.Count > 0) failed++;
    }
}
return failed == 0 ? 0 : 1;
