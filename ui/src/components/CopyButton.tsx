import { useState } from "react";
import { LuCopy, LuCopyCheck } from "react-icons/lu";

const CopyButton = ({ text, className = "" }: { text: string; className?: string }) => {
  const [isCopied, setIsCopied] = useState(false);

  const handleCopy = async () => {
    try {
      if (navigator.clipboard) {
        await navigator.clipboard.writeText(text);
      } else {
        alert(text);
      }
      setIsCopied(true);

      // Revert back to original icon after 200ms
      setTimeout(() => {
        setIsCopied(false);
      }, 1000);
    } catch (err) {
      console.error("Failed to copy text: ", err);
    }
  };

  return (
    <button
      onClick={handleCopy}
      // Merging passed className with required styling
      className={`p-1 rounded-md hover:bg-gray-200 dark:hover:bg-slate-700 transition-colors focus:outline-none ${className}`}
      aria-label={isCopied ? "Copied" : "Copy to clipboard"}
      type="button"
    >
      {isCopied ? <LuCopyCheck className="text-green-700" /> : <LuCopy />}
    </button>
  );
};

export default CopyButton;
